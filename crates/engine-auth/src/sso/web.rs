//! The pages at the end of a provider's sign-in, the same for every
//! protocol. All their text is in the message catalogue.

use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use minijinja::context;

use super::{Claims, LinkOutcome, Provider, SignInOutcome, UnlinkOutcome};
use crate::web::{
    Client, FormData, Web, begin_provider_session, csrf_ok, forbidden_csrf, see_other, server_error,
};

/// A message page: message ids, which may name the `provider`.
pub(crate) fn message(
    web: &Web,
    status: StatusCode,
    title: &str,
    message: &str,
    provider: Option<&str>,
) -> Response {
    web.ui.page(
        status,
        "engine/message.html",
        context! {
            title, message, provider,
            link => context! { url => "/account/login/", label => "back-to-sign-in" },
        },
    )
}

pub(crate) fn not_found(web: &Web) -> Response {
    message(
        web,
        StatusCode::NOT_FOUND,
        "provider-not-found-title",
        "provider-not-found",
        None,
    )
}

pub(crate) fn limited(web: &Web) -> Response {
    message(
        web,
        StatusCode::TOO_MANY_REQUESTS,
        "provider-limited-title",
        "provider-limited",
        None,
    )
}

/// Sign in with a verified identity, or say why not.
pub(crate) async fn sign_in(
    web: &Web,
    p: Provider<'_>,
    claims: &Claims,
    next: &str,
    client: &Client,
    headers: &HeaderMap,
) -> Response {
    let auth = &web.auth;
    let ip = auth.client_ip(client);
    let outcome = match auth.provider_sign_in(p, claims, ip.as_deref()).await {
        Ok(o) => o,
        Err(e) => return server_error(web, e),
    };
    let (status, title, text) = match outcome {
        SignInOutcome::Ok(user) | SignInOutcome::Created(user) => {
            return begin_provider_session(web, client, headers, &user, next).await;
        }
        SignInOutcome::Limited => return limited(web),
        SignInOutcome::Blocked => (
            StatusCode::FORBIDDEN,
            "provider-blocked-title",
            "provider-blocked",
        ),
        SignInOutcome::NotLinked => (
            StatusCode::FORBIDDEN,
            "provider-no-account-title",
            "provider-no-account",
        ),
        SignInOutcome::EmailInUse => (
            StatusCode::CONFLICT,
            "provider-link-first-title",
            "provider-link-first",
        ),
        SignInOutcome::NoVerifiedEmail => (
            StatusCode::FORBIDDEN,
            "provider-email-needed-title",
            "provider-email-needed",
        ),
        SignInOutcome::Unverified(user) => {
            if let Err(e) = auth.resend_verification(&user).await {
                return server_error(web, e);
            }
            (
                StatusCode::FORBIDDEN,
                "provider-confirm-email-title",
                "provider-confirm-email",
            )
        }
    };
    message(web, status, title, text, Some(p.label))
}

/// Link a verified identity to the account `user_id`, which started it.
pub(crate) async fn link_done(
    web: &Web,
    p: Provider<'_>,
    claims: &Claims,
    user_id: Option<i64>,
    headers: &HeaderMap,
) -> Response {
    let not_linked = |status, text| {
        message(
            web,
            status,
            "provider-not-linked-title",
            text,
            Some(p.label),
        )
    };
    // The account that started linking must still be the one signed in.
    let session = web.auth.signed_in(headers).await;
    let Some(session) = session.filter(|se| Some(se.user.id) == user_id) else {
        return not_linked(StatusCode::FORBIDDEN, "provider-link-signed-out");
    };
    match web.auth.provider_link(session.user.id, p, claims).await {
        Ok(LinkOutcome::Linked) => see_other("/account/profile/?done=oidc-linked"),
        Ok(LinkOutcome::AlreadyLinked) => see_other("/account/profile/?done=oidc-already"),
        Ok(LinkOutcome::OtherAccount) => {
            not_linked(StatusCode::CONFLICT, "provider-link-other-account")
        }
        Ok(LinkOutcome::IssuerInUse) => not_linked(StatusCode::CONFLICT, "provider-link-second"),
        Err(e) => server_error(web, e),
    }
}

/// The profile page's *Unlink* (`issuer`), of an identity of any protocol.
pub(crate) async fn unlink(web: &Web, headers: &HeaderMap, form: &FormData) -> Response {
    let Some(session) = web.auth.signed_in(headers).await else {
        return see_other("/account/login/?next=/account/profile/");
    };
    if !csrf_ok(&session, headers, form) {
        return forbidden_csrf(&web.ui);
    }
    let issuer = form.get("issuer").unwrap_or("");
    match web.auth.provider_unlink(session.user.id, issuer).await {
        Ok(UnlinkOutcome::Unlinked) => see_other("/account/profile/?done=oidc-unlinked"),
        Ok(UnlinkOutcome::NotLinked) => see_other("/account/profile/"),
        Ok(UnlinkOutcome::LastWay) => see_other("/account/profile/?done=oidc-last"),
        Err(e) => server_error(web, e),
    }
}
