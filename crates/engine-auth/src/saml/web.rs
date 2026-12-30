//! The SAML routes:
//!
//! | Route | Does |
//! | --- | --- |
//! | `GET /account/saml/metadata/` | this site's metadata, for identity providers |
//! | `GET /account/saml/<name>/` | the providers of a federation, to choose from (`q`) |
//! | `POST /account/saml/<name>/start/` | sign in with a provider (signed-out CSRF token) |
//! | `POST /account/saml/<name>/link/` | link a provider to the signed-in account |
//! | `POST /account/saml/acs/` | the provider's answer, posted by the browser |
//! | `GET /account/saml/finish/` | the browser's next step: the sign-in itself |
//! | `POST /account/saml/unlink/` | unlink a provider (`issuer`) |
//!
//! `<name>` is a `[[auth.saml]]` provider or a federation. For a federation,
//! `start` and `link` take the provider's entity id (`entity`); without it
//! they lead to the page to choose one, which is a plain form.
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
use minijinja::context;
use serde::Deserialize;

use super::attempts::Accepted;
use super::feeds::{CHOICES, Idp, Known};
use super::response::{self, Expect, Refused, Verified, Why};
use super::xml::{self, Doc};
use super::{FederationConfig, Subject, identity_issuer};
use crate::sso::{Provider, Purpose, STATE_MINUTES, web as pages};
use crate::web::{
    Client, FormData, Web, allow_form_action, anon_csrf, anon_csrf_ok, cookie, csrf_ok,
    forbidden_csrf, safe_next, see_other, server_error, set_cookie, url_encode, with_cookies,
};

/// The form with the answer: base64 of the largest document, its `+`, `/`
/// and `=` percent-encoded at worst here and there, and a RelayState.
const MAX_FORM: usize = 2 * xml::MAX_BYTES;

/// The `/account/saml/` routes.
pub fn router(web: Web) -> Router {
    Router::new()
        .route("/account/saml/metadata/", get(metadata))
        .route("/account/saml/{name}/", get(choose))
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

fn federation<'a>(web: &'a Web, name: &str) -> Option<&'a FederationConfig> {
    web.auth.saml_federations().iter().find(|f| f.name == name)
}

/// The account rules' view of the provider or federation called `name`.
fn provider<'a>(web: &'a Web, name: &str) -> Option<Provider<'a>> {
    let one = web.auth.saml_providers().iter().find(|p| p.name == name);
    one.map(Provider::from)
        .or_else(|| federation(web, name).map(Provider::from))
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
    let cfg = web.auth.config();
    let mut subjects: Vec<Subject> = cfg.saml.iter().map(|p| p.subject).collect();
    subjects.extend(cfg.saml_federation.iter().map(|f| f.subject));
    // Which identifier the site needs, for providers that go by it.
    let needs = |s| subjects.contains(&s);
    let required = match (needs(Subject::PairwiseId), needs(Subject::SubjectId)) {
        (true, true) => Some("any"),
        (true, false) => Some("pairwise-id"),
        (false, true) => Some("subject-id"),
        (false, false) => None,
    };
    let extensions = required.map_or(String::new(), |r| {
        format!(
            "<md:Extensions><mdattr:EntityAttributes \
             xmlns:mdattr=\"urn:oasis:names:tc:SAML:metadata:attribute\">\
             <saml:Attribute xmlns:saml=\"{}\" \
             NameFormat=\"urn:oasis:names:tc:SAML:2.0:attrname-format:uri\" \
             Name=\"urn:oasis:names:tc:SAML:profiles:subject-id:req\">\
             <saml:AttributeValue>{r}</saml:AttributeValue></saml:Attribute>\
             </mdattr:EntityAttributes></md:Extensions>\n",
            response::SAML
        )
    });
    // For signing only: a provider must not encrypt to them. The next one
    // stands beside the current one while federations pass it on.
    let keys: String = cfg
        .saml_certificates
        .iter()
        .map(|c| {
            format!(
                "<md:KeyDescriptor use=\"signing\"><ds:KeyInfo xmlns:ds=\"{}\"><ds:X509Data>\
                 <ds:X509Certificate>{}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>\
                 </md:KeyDescriptor>\n",
                super::signature::DS,
                xml::attr(c)
            )
        })
        .collect();
    let name_id = match needs(Subject::NameId) {
        true => format!(
            "<md:NameIDFormat>{}</md:NameIDFormat>\n",
            response::PERSISTENT
        ),
        false => String::new(),
    };
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <md:EntityDescriptor xmlns:md=\"{}\" entityID=\"{}\">\n\
         {extensions}\
         <md:SPSSODescriptor AuthnRequestsSigned=\"false\" WantAssertionsSigned=\"true\" \
         protocolSupportEnumeration=\"{}\">\n\
         {keys}{name_id}\
         <md:AssertionConsumerService \
         Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" \
         Location=\"{}\" index=\"0\" isDefault=\"true\"/>\n\
         </md:SPSSODescriptor>\n\
         </md:EntityDescriptor>\n",
        super::metadata::MD,
        xml::attr(&entity_id(&web)),
        response::SAMLP,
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

#[derive(Deserialize, Default)]
struct ChooseQuery {
    q: Option<String>,
    next: Option<String>,
    /// To link the choice to the signed-in account.
    link: Option<String>,
}

/// `GET /account/saml/<name>/?q=&next=&link=1`
async fn choose(
    State(web): State<Web>,
    Path(name): Path<String>,
    Query(query): Query<ChooseQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(f) = federation(&web, &name) else {
        return pages::not_found(&web);
    };
    let link = query.link.as_deref() == Some("1");
    let (csrf, set) = if link {
        match web.auth.signed_in(&headers).await {
            Some(s) => (s.csrf, None),
            None => return see_other("/account/login/?next=/account/profile/"),
        }
    } else {
        anon_csrf(&web, &headers)
    };
    let q = query.q.unwrap_or_default();
    let mut choices = match web.auth.saml_choices(f, &q).await {
        Ok(c) => c,
        Err(e) => return server_error(&web, e),
    };
    if choices.is_empty() {
        // Nothing for these words, or nothing at all?
        match web.auth.saml_feed_state(f).await {
            Ok((0, why)) => return no_metadata(&web, f, &why),
            Ok(_) => {}
            Err(e) => return server_error(&web, e),
        }
    }
    let more = choices.len() > CHOICES;
    choices.truncate(CHOICES);
    let mut origins: Vec<String> = choices
        .iter()
        .map(|c| crate::oidc::origin_of(&c.sso_url))
        .collect();
    origins.sort();
    origins.dedup();
    let entities: Vec<_> = choices
        .iter()
        .map(|c| context! { id => c.entity_id, name => c.name })
        .collect();
    let next = safe_next(query.next.as_deref().filter(|n| !n.is_empty()), &web.home);
    let action = if link { "link" } else { "start" };
    let r = web.ui.page(
        StatusCode::OK,
        "engine/saml_choose.html",
        context! {
            title => "saml-choose-title", csrf, next, q, link, more, entities,
            provider => f.label,
            here => format!("/account/saml/{name}/"),
            action => format!("/account/saml/{name}/{action}/"),
        },
    );
    with_cookies(allow_form_action(r, &origins), set)
}

/// Nothing is known of a federation, or no longer: what to do about it is
/// in the log.
fn no_metadata(web: &Web, f: &FederationConfig, why: &str) -> Response {
    eprintln!("saml: {}: sign-in refused: {why}", f.name);
    pages::message(
        web,
        StatusCode::SERVICE_UNAVAILABLE,
        "saml-refused-title",
        "saml-no-metadata",
        Some(&f.label),
    )
}

/// The identity provider a form is about, or the page to show instead.
async fn chosen(web: &Web, name: &str, form: &FormData, link: bool) -> Result<Idp, Box<Response>> {
    if let Some(p) = web.auth.saml_providers().iter().find(|p| p.name == name) {
        return Ok(p.into());
    }
    let Some(f) = federation(web, name) else {
        return Err(pages::not_found(web).into());
    };
    let Some(entity) = form.get("entity").filter(|e| !e.is_empty()) else {
        let next = safe_next(form.get("next").filter(|n| !n.is_empty()), &web.home);
        let link = if link { "&link=1" } else { "" };
        return Err(see_other(&format!(
            "/account/saml/{name}/?next={}{link}",
            url_encode(&next)
        ))
        .into());
    };
    match web.auth.saml_entity(f, entity).await {
        Ok(Known::Usable(idp)) => Ok(*idp),
        Ok(Known::Expired(why)) => Err(no_metadata(web, f, &why).into()),
        Ok(Known::No) => Err(pages::not_found(web).into()),
        Err(e) => Err(server_error(web, e).into()),
    }
}

/// `POST /account/saml/<name>/start/`
async fn start(
    State(web): State<Web>,
    Path(name): Path<String>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if provider(&web, &name).is_none() {
        return pages::not_found(&web);
    }
    if !anon_csrf_ok(&web, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let ip = web.auth.client_ip(&client);
    match web.auth.ip_limited(ip.as_deref()).await {
        Ok(true) => return pages::limited(&web),
        Ok(false) => {}
        Err(e) => return server_error(&web, e),
    }
    let p = match chosen(&web, &name, &form, false).await {
        Ok(p) => p,
        Err(r) => return *r,
    };
    let next = safe_next(form.get("next").filter(|n| !n.is_empty()), &web.home);
    begin(&web, &p, Purpose::Login, None, &next).await
}

/// `POST /account/saml/<name>/link/`
async fn link(
    State(web): State<Web>,
    Path(name): Path<String>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    if provider(&web, &name).is_none() {
        return pages::not_found(&web);
    }
    let Some(session) = web.auth.signed_in(&headers).await else {
        return see_other("/account/login/?next=/account/profile/");
    };
    if !csrf_ok(&session, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let p = match chosen(&web, &name, &form, true).await {
        Ok(p) => p,
        Err(r) => return *r,
    };
    let user = Some(session.user.id);
    begin(&web, &p, Purpose::Link, user, "/account/profile/").await
}

/// Store the attempt and send the browser to the provider.
async fn begin(web: &Web, p: &Idp, purpose: Purpose, user_id: Option<i64>, next: &str) -> Response {
    let begun = web
        .auth
        .saml_begin(&p.provider, &p.entity_id, purpose, user_id, next);
    let started = match begun.await {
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
fn authn_request(web: &Web, p: &Idp, id: &str, now: Timestamp) -> String {
    // Asked for only where it is used: a provider that has none answers with
    // an error.
    let policy = match p.subject {
        Subject::NameId => format!(
            "<samlp:NameIDPolicy Format=\"{}\" AllowCreate=\"true\"/>",
            response::PERSISTENT
        ),
        _ => String::new(),
    };
    let mut issuer = String::new();
    xml::escape(&mut issuer, &entity_id(web), false);
    format!(
        "<samlp:AuthnRequest xmlns:samlp=\"{}\" xmlns:saml=\"{}\" ID=\"{id}\" Version=\"2.0\" \
         IssueInstant=\"{}\" Destination=\"{}\" AssertionConsumerServiceURL=\"{}\" \
         ProtocolBinding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\">\
         <saml:Issuer>{issuer}</saml:Issuer>{policy}\
         </samlp:AuthnRequest>",
        response::SAMLP,
        response::SAML,
        now.iso(),
        xml::attr(&p.sso_url),
        xml::attr(&acs_url(web)),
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
    let answer = match read(&web, form.get("SAMLResponse").unwrap_or("")).await {
        Ok(a) => a,
        Err(e) => return server_error(&web, e),
    };
    let (p, refused) = match answer {
        Ok((p, v)) => match auth.saml_answer(&p.provider, &p.entity_id, &v).await {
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
    refuse(&web, p.as_deref(), &refused)
}

/// What a posted answer says and whose it is, or why it is refused.
type Answer = Result<(Box<Idp>, Verified), (Option<Box<Idp>>, Refused)>;

/// Read and check a posted answer. The outer error is the server's.
async fn read(web: &Web, posted: &str) -> anyhow::Result<Answer> {
    let Ok(bytes) = STANDARD.decode(posted.split_ascii_whitespace().collect::<String>()) else {
        return Ok(Err((None, "the answer is not base64".into())));
    };
    let doc = match Doc::parse(&bytes) {
        Ok(d) => d,
        Err(e) => return Ok(Err((None, e.into()))),
    };
    let known = match response::claimed_issuer(&doc) {
        Some(i) => {
            let request = doc.attr(Doc::ROOT, "InResponseTo");
            web.auth.saml_issuer(&i, request).await?
        }
        None => Known::No,
    };
    let p = match known {
        Known::Usable(p) => p,
        Known::Expired(why) => return Ok(Err((None, why.into()))),
        Known::No => {
            return Ok(Err((None, "it is not from a configured provider".into())));
        }
    };
    let checked = response::check(
        &doc,
        &Expect {
            idp: &p.entity_id,
            keys: &p.keys,
            subject: p.subject,
            scopes: &p.scopes,
            scoped_email: p.scoped_email,
            sp: &entity_id(web),
            acs: &acs_url(web),
            email_attribute: &p.email_attribute,
            name_attribute: &p.name_attribute,
            groups_attribute: p.groups_attribute.as_deref(),
            now: Timestamp::now(),
            request_minutes: STATE_MINUTES,
        },
    );
    Ok(match checked {
        Ok(mut v) => {
            v.claims.issuer = identity_issuer(&p.entity_id);
            Ok((p, v))
        }
        Err(r) => Err((Some(p), r)),
    })
}

/// Say why an answer was not taken: the detail in the log, for whoever runs
/// the site, and what the visitor can do on the page.
fn refuse(web: &Web, p: Option<&Idp>, r: &Refused) -> Response {
    let whose = match p {
        Some(p) if p.scoped_email => format!("{} ({})", p.provider, p.entity_id),
        Some(p) => p.provider.clone(),
        None => "(unknown provider)".into(),
    };
    eprintln!("saml: {whose}: answer refused: {}", r.detail);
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
        Purpose::Login => pages::sign_in(&web, p, &a.claims, &a.next, &client, &headers).await,
        Purpose::Link => pages::link_done(&web, p, &a.claims, a.user_id, &headers).await,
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
