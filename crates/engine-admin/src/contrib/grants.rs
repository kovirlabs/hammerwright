//! Object-level permissions of one item (`roles`): who besides the roles
//! may see, edit, publish or delete it. Managed by those who manage
//! accounts; every grant and removal is in the audit log.

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::objects::{self, Who};
use engine_auth::web::FormData;
use engine_content::lifecycle::{Action as LAction, Event};
use engine_content::store::Key;
use minijinja::context;
use serde_json::{Map, Value as Json};

use crate::Admin;
use crate::content::title_of;

fn allowed(a: &Admin, s: &engine_auth::Session) -> Result<(), Box<Response>> {
    if s.access.can_manage_users() {
        Ok(())
    } else {
        Err(Box::new(
            a.forbidden(s, "change who may work on single items"),
        ))
    }
}

async fn audit(
    a: &Admin,
    s: &engine_auth::Session,
    headers: &HeaderMap,
    action: LAction,
    ty: &str,
    id: i64,
    change: Map<String, Json>,
) {
    let ev = Event {
        id: engine_content::lifecycle::random_hex(8),
        source: "grant",
        object_type: ty.to_string(),
        object_id: id.to_string(),
        action,
        actor: Admin::actor(s, headers),
        before: (action == LAction::Delete).then(|| change.clone()),
        after: (action != LAction::Delete).then_some(change),
        note: Some("object permission".into()),
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    let r = async {
        let mut tx = a.store().db().begin().await?;
        engine_content::lifecycle::audit::write(&mut tx, &ev).await?;
        tx.commit().await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        eprintln!("admin: recording a grant in the audit log: {e:#}");
    }
}

pub(crate) async fn page(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    let item = match a.store().get(&t.name, &Key::Id(id), None).await {
        Ok(Some(i)) => i,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let grants = match objects::grants_on(a.store().db(), &t.name, id).await {
        Ok(g) => g,
        Err(e) => return a.error(&s, e),
    };
    let roles = match a.auth().roles().await {
        Ok(r) => r
            .into_iter()
            .filter(|r| !r.is_admin)
            .map(|r| context! { name => r.name, label => r.label })
            .collect::<Vec<_>>(),
        Err(e) => return a.error(&s, e),
    };
    a.page(
        StatusCode::OK,
        "admin/permissions.html",
        a.base(&s, &format!("Who may work on “{}”", title_of(&t, &item))),
        context! {
            ty => context! { name => t.name, label => t.label },
            item => context! { id, title => title_of(&t, &item) },
            grants, roles,
            action => format!("/admin/content/{ty}/{id}/permissions/"),
            edit => format!("/admin/content/{ty}/{id}/"),
        },
    )
}

pub(crate) async fn add(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    match a.store().get(&t.name, &Key::Id(id), None).await {
        Ok(Some(_)) => {}
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    }
    let here = format!("/admin/content/{ty}/{id}/permissions/");
    let warn = |m: &str| a.flash_to(&here, engine_core::flash::Flash::warning(m));
    let who = match (
        form.get("role").filter(|r| !r.is_empty()),
        form.get("email").map(str::trim).filter(|e| !e.is_empty()),
    ) {
        (Some(r), None) => Who::Role(r.to_string()),
        (None, Some(email)) => match a.auth().user_by_email(email).await {
            Ok(Some(u)) => Who::User(u.id),
            Ok(None) => return warn("There is no account with that email address."),
            Err(e) => return a.error(&s, e),
        },
        _ => return warn("Choose a role or give one account's email address, not both."),
    };
    let on = |k: &str| form.get(k).is_some_and(|v| !v.is_empty());
    let flags = (on("view"), on("edit"), on("publish"), on("delete"));
    if !(flags.0 || flags.1 || flags.2 || flags.3) {
        return warn("Choose at least one right.");
    }
    match objects::grant(a.store().db(), &t.name, id, &who, flags, &s.user.email).await {
        Ok(_) => {
            let mut change = Map::new();
            match &who {
                Who::Role(r) => change.insert("role".into(), Json::String(r.clone())),
                Who::User(u) => change.insert("user_id".into(), Json::from(*u)),
            };
            change.insert(
                "rights".into(),
                Json::String(
                    engine_auth::access::ObjectActions::from_flags(
                        flags.0, flags.1, flags.2, flags.3,
                    )
                    .names()
                    .join(", "),
                ),
            );
            audit(&a, &s, &headers, LAction::Create, &t.name, id, change).await;
            a.flash_to(
                &here,
                engine_core::flash::Flash::success("Permission saved."),
            )
        }
        Err(e) if e.to_string().contains("no role") => warn(&e.to_string()),
        Err(e) => a.error(&s, e),
    }
}

pub(crate) async fn remove(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id, grant)): Path<(String, i64, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = allowed(&a, &s) {
        return *r;
    }
    let here = format!("/admin/content/{ty}/{id}/permissions/");
    match objects::revoke(a.store().db(), &ty, id, grant).await {
        Ok(_) => {
            let mut change = Map::new();
            change.insert("grant".into(), Json::from(grant));
            audit(&a, &s, &headers, LAction::Delete, &ty, id, change).await;
            a.flash_to(
                &here,
                engine_core::flash::Flash::success("Permission removed."),
            )
        }
        Err(e) => a.error(&s, e),
    }
}
