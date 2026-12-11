//! Privileged role changes (g2a, R14/R15): the waiting list, a second
//! administrator's approval, the single administrator's second credential,
//! and the role choice of accounts that held the old `admin` on upgrade.

use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use engine_auth::roles::RoleChange;
use engine_auth::web::{FormData, see_other};
use engine_auth::{AuthError, Proof, Session};
use minijinja::context;
use serde::Deserialize;

use crate::Admin;

#[derive(Deserialize)]
pub(crate) struct NoticeQ {
    notice: Option<String>,
}

fn message(e: &AuthError) -> Option<String> {
    match e {
        AuthError::Invalid(errs) => Some(
            errs.iter()
                .map(|(f, m)| format!("{} {m}.", capitalised(f)))
                .collect::<Vec<_>>()
                .join(" "),
        ),
        AuthError::NotFound => Some("There is no such role change waiting.".into()),
        _ => None,
    }
}

fn capitalised(f: &str) -> String {
    let mut c = f.chars();
    c.next()
        .map(|h| h.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn notice_text(n: Option<&str>) -> Option<&'static str> {
    match n? {
        "waiting" => Some("The change waits for a second administrator's approval."),
        "applied" => Some("The role change is done. It is in the audit log."),
        "cancelled" => Some("The role change was withdrawn."),
        _ => None,
    }
}

async fn list(
    a: &Admin,
    s: &Session,
    status: StatusCode,
    notice: Option<&str>,
    error: Option<String>,
) -> Response {
    let requests = match a.auth().role_requests().await {
        Ok(r) => r,
        Err(e) => return a.error(s, e),
    };
    a.page(
        status,
        "admin/role_requests.html",
        a.base(s, "Role changes"),
        context! {
            requests, me => s.user.email, notice => notice_text(notice), error,
        },
    )
}

/// Where a privileged role change goes next.
pub(crate) fn after_request(user_id: i64, c: RoleChange) -> Response {
    match c {
        RoleChange::SecondCredential => {
            see_other(&format!("/admin/role-requests/{user_id}/confirm/"))
        }
        RoleChange::Waiting => see_other("/admin/role-requests/?notice=waiting"),
        RoleChange::Applied => see_other("/admin/role-requests/?notice=applied"),
    }
}

/// `GET /admin/role-requests/`.
pub(crate) async fn page(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<NoticeQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.is_admin() {
        return a.forbidden(&s, "see role changes");
    }
    list(&a, &s, StatusCode::OK, q.notice.as_deref(), None).await
}

/// `POST /admin/role-requests/{id}/approve/`: a second administrator.
pub(crate) async fn approve(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = Admin::change_recheck(&s, "/admin/role-requests/") {
        return r;
    }
    // The roles the approver was shown (the request may have changed since).
    let shown: Vec<String> = form
        .0
        .iter()
        .filter(|(k, _)| k == "roles")
        .map(|(_, v)| v.clone())
        .collect();
    match a
        .auth()
        .approve_role_change(&s, id, &shown, &Admin::actor(&s, &headers))
        .await
    {
        Ok(c) => after_request(id, c),
        Err(e) => match message(&e) {
            Some(m) => list(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, None, Some(m)).await,
            None => a.error(&s, e.into_anyhow()),
        },
    }
}

/// `POST /admin/role-requests/{id}/cancel/`: withdraw or decline.
pub(crate) async fn cancel(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    match a.auth().cancel_role_change(&s, id).await {
        Ok(()) => see_other("/admin/role-requests/?notice=cancelled"),
        Err(e) => match message(&e) {
            Some(m) => list(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, None, Some(m)).await,
            None => a.error(&s, e.into_anyhow()),
        },
    }
}

/// `s` as one word of a POSIX shell: an email address may hold `$`, a
/// backquote or a quote, and the command is there to be copied.
fn shell_word(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "@._+-".contains(c);
    if !s.is_empty() && s.chars().all(plain) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The command that prints a host-shell code for `r`.
fn host_command(r: &engine_auth::roles::RoleRequest) -> String {
    format!(
        "engine user role-code --email={} --for={}",
        shell_word(&r.requested_by),
        shell_word(&r.email)
    )
}

async fn confirm_view(
    a: &Admin,
    s: &Session,
    id: i64,
    status: StatusCode,
    error: Option<String>,
) -> Response {
    let request = match a.auth().role_requests().await {
        Ok(r) => r.into_iter().find(|r| r.user_id == id),
        Err(e) => return a.error(s, e),
    };
    let Some(request) = request else {
        return a.not_found(s);
    };
    let command = host_command(&request);
    a.page(
        status,
        "admin/role_confirm.html",
        a.base(s, "Confirm the role change"),
        context! {
            request, error, command,
            minutes => engine_auth::roles::HOST_CODE_MINUTES,
        },
    )
}

/// `GET /admin/role-requests/{id}/confirm/`: the single administrator's
/// second credential.
pub(crate) async fn confirm_page(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<i64>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = Admin::change_recheck(&s, uri.path()) {
        return r;
    }
    // The passkey script loads only on a full page: a boosted (htmx)
    // request is told to navigate here for real.
    if headers.contains_key("hx-request") {
        let mut r = StatusCode::OK.into_response();
        if let Ok(v) = axum::http::HeaderValue::from_str(uri.path()) {
            r.headers_mut().insert("hx-redirect", v);
        }
        return r;
    }
    confirm_view(&a, &s, id, StatusCode::OK, None).await
}

/// `POST /admin/role-requests/{id}/confirm/`: `credential` (another
/// passkey), `code` (a recovery code) or `host_code` (a one-time code from
/// the host shell).
pub(crate) async fn confirm(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    client: engine_auth::web::Client,
    Path(id): Path<i64>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = Admin::change_recheck(&s, uri.path()) {
        return r;
    }
    let proof = match (
        form.get("credential").filter(|c| !c.is_empty()),
        form.get("code"),
        form.get("host_code"),
    ) {
        (Some(c), _, _) => Proof::Passkey(c),
        (None, Some(code), _) => Proof::Code(code),
        (None, None, Some(code)) => Proof::HostCode(code),
        (None, None, None) => {
            return confirm_view(&a, &s, id, StatusCode::BAD_REQUEST, None).await;
        }
    };
    let ip = a.auth().client_ip(&client);
    match a
        .auth()
        .confirm_role_change(&s, id, proof, ip.as_deref(), &Admin::actor(&s, &headers))
        .await
    {
        Ok(c) => after_request(id, c),
        Err(e) => match message(&e) {
            Some(m) => confirm_view(&a, &s, id, StatusCode::UNPROCESSABLE_ENTITY, Some(m)).await,
            None => a.error(&s, e.into_anyhow()),
        },
    }
}

async fn choice_view(
    a: &Admin,
    s: &Session,
    status: StatusCode,
    error: Option<String>,
) -> Response {
    let roles = match a.auth().roles().await {
        Ok(r) => r,
        Err(e) => return a.error(s, e),
    };
    let choices: Vec<_> = s
        .access
        .role_choices
        .iter()
        .filter_map(|n| roles.iter().find(|r| r.name == *n))
        .map(|r| context! { name => r.name, label => r.label })
        .collect();
    a.page(
        status,
        "admin/role_choice.html",
        a.base(s, "Choose your role"),
        context! { choices, error },
    )
}

/// `GET /admin/role-choice/`: accounts that held the old all-powerful
/// `admin` (R14) or several roles (D039) choose their one role after a
/// fresh check.
pub(crate) async fn choice_page(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.role_choice_due {
        return see_other("/admin/");
    }
    if let Some(r) = Admin::change_recheck(&s, "/admin/role-choice/") {
        return r;
    }
    choice_view(&a, &s, StatusCode::OK, None).await
}

/// `POST /admin/role-choice/` with `role`.
pub(crate) async fn choose(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Some(r) = Admin::change_recheck(&s, "/admin/role-choice/") {
        return r;
    }
    let role = form.get("role").unwrap_or("");
    match a
        .auth()
        .choose_role(&s, role, &Admin::actor(&s, &headers))
        .await
    {
        Ok(()) => see_other("/admin/"),
        Err(e) => match message(&e) {
            Some(m) => choice_view(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, Some(m)).await,
            None => a.error(&s, e.into_anyhow()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::shell_word;

    #[test]
    fn addresses_are_one_shell_word() {
        assert_eq!(shell_word("a.b+c@example.org"), "a.b+c@example.org");
        assert_eq!(shell_word("$(id)@example.org"), "'$(id)@example.org'");
        assert_eq!(shell_word("a'`id`@example.org"), r"'a'\''`id`@example.org'");
    }
}
