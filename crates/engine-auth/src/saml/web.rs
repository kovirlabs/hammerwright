//! The SAML routes:
//!
//! | Route | Does |
//! | --- | --- |
//! | `GET /account/saml/metadata/` | this site's metadata, for identity providers |
//! | `POST /account/saml/<name>/start/` | sign in with a provider (signed-out CSRF token) |
//! | `POST /account/saml/<name>/link/` | link a provider to the signed-in account |
//! | `POST /account/saml/acs/` | the provider's answer, posted by the browser |
//! | `GET /account/saml/finish/` | the browser's next step: the sign-in itself |
//! | `POST /account/saml/unlink/` | unlink a provider (`issuer`) |
//!
//! The provider's page posts the answer here from another site, so the
//! browser sends no SameSite cookie with it, and the answer alone does not
//! say whose browser it came in: someone could have got it for their own
//! account and have a visitor's browser post it. So the answer signs nobody
//! in. It is checked and kept with the request it answers, and the browser is
//! sent on to `finish` with a one-time ticket. That is a GET, which
//! `SameSite=Lax` cookies do come with, and only the browser that has both
//! the cookie of that request and the ticket is signed in.

use std::io::Write as _;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use engine_db::Timestamp;
use serde::Deserialize;

use super::attempts::Accepted;
use super::response::{self, Expect, Refused, Verified, Why};
use super::xml::{self, Doc};
use super::{ProviderConfig, identity_issuer};
use crate::sso::{Purpose, STATE_MINUTES, web as pages};
use crate::web::{
    Client, FormData, Web, anon_csrf_ok, cookie, csrf_ok, forbidden_csrf, safe_next, see_other,
    server_error, set_cookie, url_encode, with_cookies,
};

/// The form with the answer: base64 of the largest document, its `+`, `/`
/// and `=` percent-encoded at worst here and there, and a RelayState.
const MAX_FORM: usize = 2 * xml::MAX_BYTES;

/// The `/account/saml/` routes.
pub fn router(web: Web) -> Router {
    Router::new()
        .route("/account/saml/metadata/", get(metadata))
        .route("/account/saml/{name}/start/", post(start))
        .route("/account/saml/{name}/link/", post(link))
        .route(
            "/account/saml/acs/",
            post(acs).layer(DefaultBodyLimit::max(MAX_FORM)),
        )
        .route("/account/saml/finish/", get(finish))
        .route("/account/saml/unlink/", post(unlink))
        .with_state(web)
}

fn provider<'a>(web: &'a Web, name: &str) -> Option<&'a ProviderConfig> {
    web.auth.saml_providers().iter().find(|p| p.name == name)
}

/// This site's entity id: its metadata's address.
fn entity_id(web: &Web) -> String {
    format!("{}/account/saml/metadata/", web.auth.public_url())
}

fn acs_url(web: &Web) -> String {
    format!("{}/account/saml/acs/", web.auth.public_url())
}

fn cookie_name(web: &Web) -> &'static str {
    if web.auth.config().cookie_secure {
        "__Host-hammerwright_saml"
    } else {
        "hammerwright_saml"
    }
}

fn attempt_cookie(web: &Web, value: &str, max_age: u64) -> HeaderValue {
    // Lax: `finish` is reached by a redirect that began on another site.
    set_cookie(
        cookie_name(web),
        value,
        max_age,
        web.auth.config().cookie_secure,
        "Lax",
    )
}

/// `GET /account/saml/metadata/`
async fn metadata(State(web): State<Web>) -> Response {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" entityID=\"{}\">\n\
         <md:SPSSODescriptor AuthnRequestsSigned=\"false\" WantAssertionsSigned=\"true\" \
         protocolSupportEnumeration=\"{}\">\n\
         <md:NameIDFormat>{}</md:NameIDFormat>\n\
         <md:AssertionConsumerService \
         Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" \
         Location=\"{}\" index=\"0\" isDefault=\"true\"/>\n\
         </md:SPSSODescriptor>\n\
         </md:EntityDescriptor>\n",
        xml::attr(&entity_id(&web)),
        response::SAMLP,
        response::PERSISTENT,
        xml::attr(&acs_url(&web)),
    );
    let mut r = body.into_response();
    crate::web::secure_headers(r.headers_mut());
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/samlmetadata+xml"),
    );
    r
}

/// `POST /account/saml/<name>/start/`
async fn start(
    State(web): State<Web>,
    Path(name): Path<String>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(p) = provider(&web, &name) else {
        return pages::not_found(&web);
    };
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let ip = web.auth.client_ip(&client);
    match web.auth.ip_limited(ip.as_deref()).await {
        Ok(true) => return pages::limited(&web),
        Ok(false) => {}
        Err(e) => return server_error(&web, e),
    }
    let next = safe_next(form.get("next").filter(|n| !n.is_empty()), &web.home);
    begin(&web, p, Purpose::Login, None, &next).await
}

/// `POST /account/saml/<name>/link/`
async fn link(
    State(web): State<Web>,
    Path(name): Path<String>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(p) = provider(&web, &name) else {
        return pages::not_found(&web);
    };
    let Some(session) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/profile/");
    };
    if !csrf_ok(&session, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let user = Some(session.user.id);
    begin(&web, p, Purpose::Link, user, "/account/profile/").await
}

/// Store the attempt and send the browser to the provider.
async fn begin(
    web: &Web,
    p: &ProviderConfig,
    purpose: Purpose,
    user_id: Option<i64>,
    next: &str,
) -> Response {
    let started = match web.auth.saml_begin(&p.name, purpose, user_id, next).await {
        Ok(s) => s,
        Err(e) => return server_error(web, e),
    };
    let request = authn_request(web, p, &started.request_id, Timestamp::now());
    match redirect_url(&p.sso_url, &request) {
        Ok(url) => with_cookies(
            see_other(&url),
            [attempt_cookie(
                web,
                &started.cookie,
                (STATE_MINUTES * 60) as u64,
            )],
        ),
        Err(e) => server_error(web, e.into()),
    }
}

/// The request. It is not signed: it asks for nothing but an answer to this
/// site's own address, which the provider has from the metadata.
fn authn_request(web: &Web, p: &ProviderConfig, id: &str, now: Timestamp) -> String {
    let mut issuer = String::new();
    xml::escape(&mut issuer, &entity_id(web), false);
    format!(
        "<samlp:AuthnRequest xmlns:samlp=\"{}\" xmlns:saml=\"{}\" ID=\"{id}\" Version=\"2.0\" \
         IssueInstant=\"{}\" Destination=\"{}\" AssertionConsumerServiceURL=\"{}\" \
         ProtocolBinding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\">\
         <saml:Issuer>{issuer}</saml:Issuer>\
         <samlp:NameIDPolicy Format=\"{}\" AllowCreate=\"true\"/>\
         </samlp:AuthnRequest>",
        response::SAMLP,
        response::SAML,
        now.iso(),
        xml::attr(&p.sso_url),
        xml::attr(&acs_url(web)),
        response::PERSISTENT,
    )
}

/// The HTTP-Redirect binding: deflated, base64, in the query.
fn redirect_url(sso_url: &str, request: &str) -> std::io::Result<String> {
    let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    z.write_all(request.as_bytes())?;
    let message = STANDARD.encode(z.finish()?);
    let sep = if sso_url.contains('?') { '&' } else { '?' };
    Ok(format!(
        "{sso_url}{sep}SAMLRequest={}",
        url_encode(&message)
    ))
}

/// `POST /account/saml/acs/` (`SAMLResponse`). No CSRF token and no cookie:
/// see the module's text.
async fn acs(
    State(web): State<Web>,
    client: Client,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let auth = &web.auth;
    let ip = auth.client_ip(&client);
    let ip = ip.as_deref();
    match auth.ip_limited(ip).await {
        Ok(true) => return pages::limited(&web),
        Ok(false) => {}
        Err(e) => return server_error(&web, e),
    }
    let (p, refused) = match read(&web, form.get("SAMLResponse").unwrap_or("")) {
        Ok((p, v)) => match auth.saml_answer(&p.name, &v).await {
            Ok(Accepted::Ticket(t)) => {
                return see_other(&format!("/account/saml/finish/?ticket={}", url_encode(&t)));
            }
            Ok(Accepted::Replayed) => (Some(p), "its assertion was used before".into()),
            Ok(Accepted::NotAsked) => (
                Some(p),
                Refused {
                    why: Why::NotAsked,
                    detail: "its request is not in progress (expired, already answered, or not \
                             made by this site)"
                        .into(),
                },
            ),
            Err(e) => return server_error(&web, e),
        },
        Err(r) => r,
    };
    if let Err(e) = auth.provider_failure(ip).await {
        return server_error(&web, e);
    }
    refuse(&web, p, &refused)
}

/// Read and check a posted answer: whose it is, and what it says.
fn read<'a>(
    web: &'a Web,
    posted: &str,
) -> Result<(&'a ProviderConfig, Verified), (Option<&'a ProviderConfig>, Refused)> {
    let bytes = STANDARD
        .decode(posted.split_ascii_whitespace().collect::<String>())
        .map_err(|_| (None, "the answer is not base64".into()))?;
    let doc = Doc::parse(&bytes).map_err(|e| (None, e.into()))?;
    let p = response::claimed_issuer(&doc)
        .and_then(|i| web.auth.saml_providers().iter().find(|p| p.entity_id == i))
        .ok_or_else(|| (None, "it is not from a configured provider".into()))?;
    let mut v = response::check(
        &doc,
        &Expect {
            idp: &p.entity_id,
            keys: &p.keys,
            sp: &entity_id(web),
            acs: &acs_url(web),
            email_attribute: &p.email_attribute,
            name_attribute: &p.name_attribute,
            now: Timestamp::now(),
            request_minutes: STATE_MINUTES,
        },
    )
    .map_err(|r| (Some(p), r))?;
    v.claims.issuer = identity_issuer(&p.entity_id);
    Ok((p, v))
}

/// Say why an answer was not taken: the detail in the log, for whoever runs
/// the site, and what the visitor can do on the page.
fn refuse(web: &Web, p: Option<&ProviderConfig>, r: &Refused) -> Response {
    eprintln!(
        "saml: {}: answer refused: {}",
        p.map_or("(unknown provider)", |p| &p.name),
        r.detail
    );
    let text = match (r.why, p) {
        (_, None) => "saml-unknown-provider",
        (Why::Invalid, _) => "saml-invalid",
        (Why::NotAsked, _) => "saml-not-asked",
        (Why::Encrypted, _) => "saml-encrypted",
        (Why::NoPersistentId, _) => "saml-no-persistent-id",
        (Why::ProviderFailed, _) => "saml-provider-failed",
    };
    pages::message(
        web,
        StatusCode::BAD_REQUEST,
        "saml-refused-title",
        text,
        p.map(|p| p.label.as_str()),
    )
}

#[derive(Deserialize, Default)]
struct FinishQuery {
    ticket: Option<String>,
}

/// `GET /account/saml/finish/?ticket=`
async fn finish(
    State(web): State<Web>,
    Query(q): Query<FinishQuery>,
    client: Client,
    headers: HeaderMap,
) -> Response {
    let auth = &web.auth;
    let ip = auth.client_ip(&client);
    let ip = ip.as_deref();
    match auth.ip_limited(ip).await {
        Ok(true) => return pages::limited(&web),
        Ok(false) => {}
        Err(e) => return server_error(&web, e),
    }
    let pending = match (cookie(&headers, cookie_name(&web)), &q.ticket) {
        (Some(token), Some(ticket)) => match auth.saml_claim(&token, ticket).await {
            Ok(p) => p,
            Err(e) => return server_error(&web, e),
        },
        _ => None,
    };
    let found = pending.and_then(|a| Some((provider(&web, &a.provider)?, a)));
    let Some((p, a)) = found else {
        // The cookie stays: a sign-in this browser did start goes on.
        if let Err(e) = auth.provider_failure(ip).await {
            return server_error(&web, e);
        }
        eprintln!("saml: sign-in refused: not this browser's, or expired, or used");
        return pages::message(
            &web,
            StatusCode::BAD_REQUEST,
            "saml-refused-title",
            "saml-not-this-browser",
            None,
        );
    };
    let r = match a.purpose {
        Purpose::Login => {
            pages::sign_in(&web, p.into(), &a.claims, &a.next, &client, &headers).await
        }
        Purpose::Link => pages::link_done(&web, p.into(), &a.claims, a.user_id, &headers).await,
    };
    with_cookies(r, [attempt_cookie(&web, "", 0)])
}

/// `POST /account/saml/unlink/` (`issuer`).
async fn unlink(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    pages::unlink(&web, &headers, &form).await
}
