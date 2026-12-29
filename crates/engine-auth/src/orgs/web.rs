//! The organisation pages, in the account area (the sign-in compartment):
//!
//! | Route | What |
//! |---|---|
//! | `GET/POST /account/organisations/` | your organisations; create one |
//! | `GET/POST /account/organisations/{id}/` | members, invitations, roles, hand-over |
//! | `GET/POST /account/invitation/?token=` | accept an invitation (signing in or creating the account first) |
//!
//! Every form is a plain POST with the session's CSRF token (the invitation
//! page's new-account form: the signed-out token), so the pages work
//! without JavaScript on any phone.

use std::collections::BTreeMap;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use engine_core::web::{Client, FormData, url_encode};
use minijinja::context;
use serde::Deserialize;

use super::{ADMIN, OWNER, manages};
use crate::AuthError;
use crate::accounts::{Session, Stage};
use crate::web::{
    Web, anon_csrf, anon_csrf_ok, csrf_ok, forbidden_csrf, not_found, see_other, server_error,
    with_cookies,
};

/// The routes (merged into [`crate::web::router`]).
pub(crate) fn routes() -> Router<Web> {
    Router::new()
        .route("/account/organisations/", get(list_page).post(list_post))
        .route("/account/organisations/{id}/", get(org_page).post(org_post))
        .route(
            "/account/invitation/",
            get(invitation_page).post(invitation_post),
        )
}

#[derive(Deserialize, Default)]
struct Q {
    done: Option<String>,
    token: Option<String>,
}

/// The `done=` notices (message ids the templates translate).
fn notice(done: Option<&str>) -> Option<&'static str> {
    Some(match done? {
        "created" => "org-notice-created",
        "joined" => "org-notice-joined",
        "renamed" => "org-notice-renamed",
        "invited" => "org-notice-invited",
        "revoked" => "org-notice-revoked",
        "role" => "org-notice-role",
        "removed" => "org-notice-removed",
        "left" => "org-notice-left",
        "offered" => "org-notice-offered",
        "cancelled" => "org-notice-cancelled",
        "handed" => "org-notice-handed",
        _ => return None,
    })
}

fn login_first(path: &str) -> Response {
    see_other(&format!("/account/login/?next={}", url_encode(path)))
}

fn errors_of(e: AuthError) -> Result<(StatusCode, BTreeMap<String, String>), AuthError> {
    match e {
        AuthError::Invalid(errs) => {
            Ok((StatusCode::UNPROCESSABLE_ENTITY, errs.into_iter().collect()))
        }
        AuthError::Limited => Ok((
            StatusCode::TOO_MANY_REQUESTS,
            BTreeMap::from([(
                "email".to_string(),
                "can't be invited now: too many invitations this hour; try again later".to_string(),
            )]),
        )),
        e => Err(e),
    }
}

// ----- the list ----------------------------------------------------------------

async fn list_page(State(web): State<Web>, headers: HeaderMap, Query(q): Query<Q>) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return login_first("/account/organisations/");
    };
    list_view(
        &web,
        &s,
        StatusCode::OK,
        notice(q.done.as_deref()),
        "",
        BTreeMap::new(),
    )
    .await
}

async fn list_view(
    web: &Web,
    s: &Session,
    status: StatusCode,
    notice: Option<&str>,
    name: &str,
    errors: BTreeMap<String, String>,
) -> Response {
    let orgs = match web.auth.organisations_of(s.user.id).await {
        Ok(v) => v,
        Err(e) => return server_error(web, e),
    };
    let may_create = web.auth.may_create_organisation(&s.user);
    web.ui.page(
        status,
        "engine/organisations.html",
        context! {
            title => "organisations",
            csrf => s.csrf,
            orgs, may_create, notice, name, errors,
        },
    )
}

async fn list_post(
    State(web): State<Web>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Some(s) = web.auth.signed_in(&headers).await else {
        return login_first("/account/organisations/");
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let name = form.get("name").unwrap_or("");
    match web.auth.create_organisation(&s.user, name).await {
        Ok(org) => see_other(&format!("/account/organisations/{}/?done=created", org.id)),
        Err(e) => match errors_of(e) {
            Ok((status, errors)) => list_view(&web, &s, status, None, name, errors).await,
            Err(e) => server_error(&web, e.into_anyhow()),
        },
    }
}

// ----- one organisation ------------------------------------------------------------

async fn org_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<Q>,
) -> Response {
    let Ok(id) = id.parse::<i64>() else {
        return not_found(&web);
    };
    let Some(s) = web.auth.signed_in(&headers).await else {
        return login_first(&format!("/account/organisations/{id}/"));
    };
    org_view(
        &web,
        &s,
        id,
        StatusCode::OK,
        notice(q.done.as_deref()),
        BTreeMap::new(),
    )
    .await
}

async fn org_view(
    web: &Web,
    s: &Session,
    id: i64,
    status: StatusCode,
    notice: Option<&str>,
    errors: BTreeMap<String, String>,
) -> Response {
    let role = match web.auth.org_role(id, s.user.id).await {
        Ok(Some(r)) => r,
        // Not a member: the same answer as no such organisation.
        Ok(None) => return not_found(web),
        Err(e) => return server_error(web, e),
    };
    let org = match web.auth.organisation(id).await {
        Ok(Some(o)) => o,
        Ok(None) => return not_found(web),
        Err(e) => return server_error(web, e),
    };
    let members = match web.auth.members(id).await {
        Ok(m) => m,
        Err(e) => return server_error(web, e),
    };
    let manager = manages(&role);
    let invitations = if manager {
        match web.auth.invitations(id).await {
            Ok(v) => v,
            Err(e) => return server_error(web, e),
        }
    } else {
        Vec::new()
    };
    let owner = role == OWNER;
    // The roles this account may give: the owner every role but its own,
    // an admin the site's roles.
    let cfg = web.auth.org_config();
    let assignable: Vec<&str> = cfg
        .all_roles()
        .into_iter()
        .filter(|r| *r != OWNER && (owner || *r != ADMIN))
        .collect();
    let handover_name = org.handover_to.and_then(|to| {
        members.iter().find(|m| m.user_id == to).map(|m| {
            if m.name.trim().is_empty() {
                m.email.clone()
            } else {
                m.name.clone()
            }
        })
    });
    let offered_to_me = org.handover_to == Some(s.user.id);
    web.ui.page(
        status,
        "engine/organisation.html",
        context! {
            title => "organisations",
            csrf => s.csrf,
            me => s.user.id,
            org, role, manager, owner, members, invitations, assignable,
            default_role => cfg.default_role(),
            handover_name, offered_to_me, notice, errors,
        },
    )
}

async fn org_post(
    State(web): State<Web>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let Ok(id) = id.parse::<i64>() else {
        return not_found(&web);
    };
    let Some(s) = web.auth.signed_in(&headers).await else {
        return login_first(&format!("/account/organisations/{id}/"));
    };
    if !csrf_ok(&s, &headers, &form) {
        return forbidden_csrf(&web.ui);
    }
    let member = || {
        form.get("member")
            .and_then(|m| m.parse::<i64>().ok())
            .unwrap_or(0)
    };
    let auth = &web.auth;
    let user = &s.user;
    let (result, done) = match form.get("action") {
        Some("rename") => (
            auth.rename_organisation(id, user, form.get("name").unwrap_or(""))
                .await,
            "renamed",
        ),
        Some("invite") => (
            auth.invite(id, user, form.get("email").unwrap_or(""), form.get("role"))
                .await
                .map(|_| ()),
            "invited",
        ),
        Some("revoke") => {
            let inv = form
                .get("invitation")
                .and_then(|i| i.parse().ok())
                .unwrap_or(0);
            (
                auth.revoke_invitation(id, user, inv).await.map(|_| ()),
                "revoked",
            )
        }
        Some("role") => (
            auth.set_org_role(id, user, member(), form.get("role").unwrap_or(""))
                .await,
            "role",
        ),
        Some("remove") => (auth.remove_member(id, user, member()).await, "removed"),
        Some("leave") => (auth.remove_member(id, user, user.id).await, "left"),
        Some("handover") => (auth.offer_handover(id, user, member()).await, "offered"),
        Some("cancel-handover") => (auth.cancel_handover(id, user).await, "cancelled"),
        Some("accept-handover") => (auth.accept_handover(id, user).await, "handed"),
        _ => return not_found(&web),
    };
    match result {
        Ok(()) if done == "left" => see_other("/account/organisations/?done=left"),
        Ok(()) => see_other(&format!("/account/organisations/{id}/?done={done}")),
        Err(AuthError::NotFound) => not_found(&web),
        Err(e) => match errors_of(e) {
            Ok((status, errors)) => org_view(&web, &s, id, status, None, errors).await,
            Err(e) => server_error(&web, e.into_anyhow()),
        },
    }
}

// ----- accepting an invitation ---------------------------------------------------

async fn invitation_page(
    State(web): State<Web>,
    headers: HeaderMap,
    Query(q): Query<Q>,
) -> Response {
    let token = q.token.unwrap_or_default();
    invitation_view(&web, &headers, &token, StatusCode::OK, "", BTreeMap::new()).await
}

async fn invitation_view(
    web: &Web,
    headers: &HeaderMap,
    token: &str,
    status: StatusCode,
    name: &str,
    errors: BTreeMap<String, String>,
) -> Response {
    let offer = match web.auth.invitation_offer(token).await {
        Ok(Some(o)) => o,
        Ok(None) => {
            return web.ui.page(
                StatusCode::NOT_FOUND,
                "engine/message.html",
                context! { title => "org-invitation", message => "org-invitation-gone" },
            );
        }
        Err(e) => return server_error(web, e),
    };
    let here = format!("/account/invitation/?token={token}");
    // Signed in: join (with the invited address) or say whose it is.
    if let Some(s) = web.auth.signed_in(headers).await {
        return web.ui.page(
            status,
            "engine/invitation.html",
            context! {
                title => "org-invitation",
                csrf => s.csrf,
                offer, token,
                signed_in => true,
                matches => s.user.email == offer.email,
                errors,
            },
        );
    }
    let has_account = match web.auth.user_by_email(&offer.email).await {
        Ok(u) => u.is_some(),
        Err(e) => return server_error(web, e),
    };
    let (csrf, set) = anon_csrf(web, headers);
    with_cookies(
        web.ui.page(
            status,
            "engine/invitation.html",
            context! {
                title => "org-invitation",
                csrf, offer, token, name, errors,
                signed_in => false,
                has_account,
                login => format!("/account/login/?next={}", url_encode(&here)),
            },
        ),
        set,
    )
}

async fn invitation_post(
    State(web): State<Web>,
    client: Client,
    headers: HeaderMap,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let token = form.get("token").unwrap_or("").to_string();
    match form.get("action") {
        Some("join") => {
            let Some(s) = web.auth.signed_in(&headers).await else {
                return login_first(&format!("/account/invitation/?token={token}"));
            };
            if !csrf_ok(&s, &headers, &form) {
                return forbidden_csrf(&web.ui);
            }
            match web.auth.accept_invitation(&token, &s.user).await {
                Ok(org) => see_other(&format!("/account/organisations/{}/?done=joined", org.id)),
                Err(e) => match errors_of(e) {
                    Ok((status, errors)) => {
                        invitation_view(&web, &headers, &token, status, "", errors).await
                    }
                    Err(e) => server_error(&web, e.into_anyhow()),
                },
            }
        }
        Some("create") => {
            if !anon_csrf_ok(&web, &headers, &form) {
                return forbidden_csrf(&web.ui);
            }
            let name = form.get("name").unwrap_or("").to_string();
            let password = form.get("password").unwrap_or("");
            match web
                .auth
                .accept_invitation_new(&token, &name, password)
                .await
            {
                Ok((user, org)) => {
                    let ip = web.auth.client_ip(&client);
                    let t = match web
                        .auth
                        .start_session(
                            user.id,
                            Stage::Full,
                            crate::SignedBy::Other,
                            ip.as_deref(),
                            &client.user_agent,
                        )
                        .await
                    {
                        Ok(t) => t,
                        Err(e) => return server_error(&web, e),
                    };
                    with_cookies(
                        see_other(&format!("/account/organisations/{}/?done=joined", org.id)),
                        [web.auth.session_cookie(&t)],
                    )
                }
                Err(e) => match errors_of(e) {
                    Ok((status, errors)) => {
                        invitation_view(&web, &headers, &token, status, &name, errors).await
                    }
                    Err(e) => server_error(&web, e.into_anyhow()),
                },
            }
        }
        _ => not_found(&web),
    }
}
