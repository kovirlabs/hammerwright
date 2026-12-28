//! `/admin/workflows/`: workflow definitions (admin and super-admin only).
//!
//! A definition is for a content type and an optional section (`''`, the
//! whole type; `path:<prefix>`; `term:<name>`), with ordered steps. Each
//! step names a role or one user (by email), a quorum and how many hours it
//! may take. Saving replaces the steps; items in review keep their step
//! number (clamped to the steps there are now). Deleting a definition
//! leaves its items in review with the one-step workflow.

use axum::Form;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::Session;
use engine_auth::web::FormData;
use engine_core::flash::Flash;
use minijinja::context;

use crate::Admin;
use crate::workflow::{Def, definitions};

/// Most steps a definition can have (the table's limit).
const MAX_STEPS: usize = 20;
/// Blank step rows offered under the existing ones.
const BLANK_ROWS: usize = 2;

mod sql {
    engine_db::statements! {
        INSERT_DEF = "INSERT INTO engine_workflow_def (item_type, section, name, quality)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (item_type, section) DO NOTHING RETURNING id";
        UPDATE_DEF = "UPDATE engine_workflow_def SET item_type = $2, section = $3, name = $4,
                quality = $5
            WHERE id = $1 AND NOT EXISTS (SELECT 1 FROM engine_workflow_def o
                WHERE o.item_type = $2 AND o.section = $3 AND o.id <> $1)
            RETURNING id";
        DELETE_DEF = "DELETE FROM engine_workflow_def WHERE id = $1";
        CLEAR_STEPS = "DELETE FROM engine_workflow_step WHERE def_id = $1";
        INSERT_STEP = "INSERT INTO engine_workflow_step
            (def_id, position, name, role, user_id, quorum, due_hours)
            VALUES ($1, $2, $3, $4, $5, $6, $7)";
        CLAMP = "UPDATE engine_workflow SET step = LEAST(step, $2) WHERE def_id = $1";
        USER_EMAILS = "SELECT id, email FROM engine_users WHERE id = ANY($1)";
    }
}

/// The roles a step can name, `(name, label)`: those that do content work
/// (not developer, admin or super-admin, D039).
async fn step_roles(a: &Admin) -> anyhow::Result<Vec<(String, String)>> {
    #[cfg(feature = "roles")]
    {
        Ok(a.auth()
            .roles()
            .await?
            .into_iter()
            .filter(|r| r.privilege == engine_auth::Privilege::None && !r.is_admin)
            .map(|r| (r.name, r.label))
            .collect())
    }
    #[cfg(not(feature = "roles"))]
    {
        let _ = a;
        Ok(Vec::new())
    }
}

/// Whether `u` holds one of the content roles in `roles` (D052): an
/// admin, super-admin or developer account, or one with no role, cannot
/// be a step's one user. Without `roles` every account has every right.
fn has_content_role(u: &engine_auth::User, roles: &[(String, String)]) -> bool {
    cfg!(not(feature = "roles")) || u.roles.iter().any(|r| roles.iter().any(|(n, _)| n == r))
}

async fn admin_only(a: &Admin, headers: &HeaderMap, uri: &Uri) -> Result<Session, crate::Refusal> {
    let s = a.require(headers, uri).await?;
    if !s.access.is_admin() {
        return Err(Box::new(a.forbidden(
            &s,
            &engine_core::i18n::t("admin-wf-forbidden-defs", &[]),
        )));
    }
    Ok(s)
}

/// `GET /admin/workflows/`.
pub(crate) async fn list(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match admin_only(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let db = a.auth().db();
    let (defs, roles) = match tokio::try_join!(definitions(db), step_roles(&a)) {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let roles: Vec<_> = roles
        .into_iter()
        .map(|(name, label)| context! { name, label })
        .collect();
    let ids: Vec<i64> = defs
        .iter()
        .flat_map(|d| d.steps.iter().filter_map(|st| st.user_id))
        .collect();
    let emails: Vec<(i64, String)> = if ids.is_empty() {
        Vec::new()
    } else {
        match sql::USER_EMAILS.bind(ids.as_slice()).fetch_all(db).await {
            Ok(r) => r,
            Err(e) => return a.error(&s, e),
        }
    };
    let reg = a.store().registry();
    let label = |ty: &str| {
        reg.get(ty)
            .map(|t| t.label.clone())
            .unwrap_or_else(|| ty.to_string())
    };
    let rows = |d: Option<&Def>| {
        let steps = d.map(|d| d.steps.as_slice()).unwrap_or_default();
        let blank = if d.is_none() { 3 } else { BLANK_ROWS };
        (0..(steps.len() + blank).min(MAX_STEPS))
            .map(|i| match steps.get(i) {
                Some(st) => context! {
                    n => i + 1, name => st.name, role => st.role, quorum => st.quorum,
                    due_hours => st.due_hours,
                    user => st.user_id.and_then(|u| emails.iter().find(|(id, _)| *id == u)).map(|(_, e)| e.clone()),
                    unfit => st.unfit,
                },
                None => context! { n => i + 1, quorum => 1, due_hours => 72 },
            })
            .collect::<Vec<_>>()
    };
    let list: Vec<_> = defs
        .iter()
        .map(|d| {
            context! {
                id => d.id, ty => d.item_type, type_label => label(&d.item_type),
                section => d.section, name => d.name, rows => rows(Some(d)),
                quality => crate::quality::form_rows(&engine_content::quality::Rules::parse(&d.quality)),
                unfit => d.steps.iter().any(|st| st.unfit),
            }
        })
        .collect();
    let types: Vec<_> = reg
        .types()
        .map(|t| context! { name => t.name, label => t.label })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/workflows.html",
        a.base(&s, &engine_core::i18n::t("admin-workflows", &[])),
        context! {
            defs => list, types, roles, new_rows => rows(None),
            new_quality => crate::quality::form_rows(&engine_content::quality::Rules::default()),
        },
    )
}

struct StepIn {
    name: String,
    role: Option<String>,
    user: Option<i64>,
    quorum: i32,
    due_hours: i32,
}

/// The steps of the form, in order; a row with no name is skipped. `Err`:
/// the catalogue key of what is wrong.
async fn steps_of(
    a: &Admin,
    form: &FormData,
    roles: &[(String, String)],
) -> Result<Vec<StepIn>, &'static str> {
    let mut out = Vec::new();
    for n in 1..=MAX_STEPS {
        let get = |k: &str| form.get(&format!("step_{k}_{n}")).unwrap_or("").trim();
        let name = get("name");
        if name.is_empty() {
            continue;
        }
        if name.chars().count() > 200 {
            return Err("admin-wf-error-name");
        }
        let role = Some(get("role")).filter(|r| !r.is_empty());
        if role.is_some_and(|r| !roles.iter().any(|(n, _)| n == r)) {
            return Err("admin-wf-error-role");
        }
        let email = get("user");
        let user = if email.is_empty() {
            None
        } else {
            match a.auth().user_by_email(email).await {
                Ok(Some(u)) if u.active && has_content_role(&u, roles) => Some(u.id),
                Ok(_) => return Err("admin-wf-error-user"),
                Err(_) => return Err("admin-wf-error-user"),
            }
        };
        if role.is_some() == user.is_some() {
            return Err("admin-wf-error-role-or-user");
        }
        let quorum = get("quorum").parse::<i32>().unwrap_or(1);
        if !(1..=20).contains(&quorum) || (user.is_some() && quorum != 1) {
            return Err("admin-wf-error-quorum");
        }
        let due_hours = get("due").parse::<i32>().unwrap_or(72);
        if !(1..=8760).contains(&due_hours) {
            return Err("admin-wf-error-due");
        }
        out.push(StepIn {
            name: name.to_string(),
            role: role.map(str::to_string),
            user,
            quorum,
            due_hours,
        });
    }
    if out.is_empty() {
        return Err("admin-wf-error-no-steps");
    }
    Ok(out)
}

/// `POST /admin/workflows/` with `action` = `save` (no `id`: a new one) or
/// `delete`.
pub(crate) async fn save(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.is_admin() {
        return a.forbidden(&s, &engine_core::i18n::t("admin-wf-forbidden-defs", &[]));
    }
    let here = "/admin/workflows/";
    let db = a.auth().db();
    let id = form.get("id").and_then(|v| v.parse::<i64>().ok());
    if form.get("action") == Some("delete") {
        let Some(id) = id else {
            return a.not_found(&s);
        };
        return match sql::DELETE_DEF.bind(id).execute(db).await {
            Ok(_) => {
                audit(&a, &s, &headers, id, "delete", None).await;
                a.flash_to(here, Flash::success("admin-wf-deleted"))
            }
            Err(e) => a.error(&s, e),
        };
    }
    let ty = form.get("type").unwrap_or("").trim();
    if a.store().registry().get(ty).is_none() {
        return a.flash_to(here, Flash::error("admin-wf-error-type"));
    }
    let section = form.get("section").unwrap_or("").trim();
    let section_ok = section.is_empty()
        || ((section.starts_with("path:") || section.starts_with("term:")) && section.len() > 5);
    if !section_ok || section.chars().count() > 200 {
        return a.flash_to(here, Flash::error("admin-wf-error-section"));
    }
    let name = form.get("name").unwrap_or("").trim();
    if name.is_empty() || name.chars().count() > 200 {
        return a.flash_to(here, Flash::error("admin-wf-error-name"));
    }
    // Each quality check's severity (a select per check; anything else
    // keeps the default).
    let mut rules = engine_content::quality::Rules::default();
    for c in engine_content::quality::Check::ALL {
        if let Some(v) = form
            .get(&format!("q_{}", c.as_str()))
            .and_then(engine_content::quality::Severity::parse)
        {
            rules.set(c, v);
        }
    }
    let quality = rules.to_text();
    let roles = match step_roles(&a).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let steps = match steps_of(&a, &form, &roles).await {
        Ok(v) => v,
        Err(key) => return a.flash_to(here, Flash::error(key)),
    };
    let r = async {
        let mut tx = db.begin().await?;
        let def: Option<(i64,)> = match id {
            Some(id) => {
                sql::UPDATE_DEF
                    .bind(id)
                    .bind(ty)
                    .bind(section)
                    .bind(name)
                    .bind(quality.as_str())
                    .fetch_optional(&mut tx)
                    .await?
            }
            None => {
                sql::INSERT_DEF
                    .bind(ty)
                    .bind(section)
                    .bind(name)
                    .bind(quality.as_str())
                    .fetch_optional(&mut tx)
                    .await?
            }
        };
        let Some((def,)) = def else {
            return anyhow::Ok(None);
        };
        sql::CLEAR_STEPS.bind(def).execute(&mut tx).await?;
        for (i, st) in steps.iter().enumerate() {
            sql::INSERT_STEP
                .bind(def)
                .bind(i as i32 + 1)
                .bind(st.name.as_str())
                .bind(st.role.as_deref())
                .bind(st.user)
                .bind(st.quorum)
                .bind(st.due_hours)
                .execute(&mut tx)
                .await?;
        }
        sql::CLAMP
            .bind(def)
            .bind(steps.len() as i32)
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(Some(def))
    }
    .await;
    match r {
        Ok(Some(def)) => {
            let changes = serde_json::json!({
                "type": ty, "section": section, "name": name, "steps": steps.len(),
                "quality": quality,
            });
            audit(
                &a,
                &s,
                &headers,
                def,
                if id.is_some() { "update" } else { "create" },
                Some(changes),
            )
            .await;
            a.flash_to(here, Flash::success("admin-wf-saved"))
        }
        Ok(None) if id.is_some() => a.flash_to(here, Flash::error("admin-wf-error-taken")),
        Ok(None) => a.flash_to(here, Flash::error("admin-wf-error-taken")),
        Err(e) => a.error(&s, e),
    }
}

/// A definition's change in the audit log.
async fn audit(
    a: &Admin,
    s: &Session,
    headers: &HeaderMap,
    id: i64,
    what: &str,
    after: Option<serde_json::Value>,
) {
    use engine_content::lifecycle::{Action as LAction, Event};
    let action = match what {
        "create" => LAction::Create,
        "delete" => LAction::Delete,
        _ => LAction::Update,
    };
    let ev = Event {
        id: engine_content::lifecycle::random_hex(8),
        source: "workflow",
        object_type: "workflow_def".into(),
        object_id: id.to_string(),
        action,
        actor: Admin::actor(s, headers),
        before: None,
        after: after.and_then(|v| v.as_object().cloned()),
        note: None,
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    let r = async {
        let mut tx = a.auth().db().begin().await?;
        engine_content::lifecycle::audit::write(&mut tx, &ev).await?;
        tx.commit().await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        eprintln!("workflow: recording a definition in the audit log: {e:#}");
    }
}
