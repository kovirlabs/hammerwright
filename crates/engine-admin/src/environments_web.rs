//! `/admin/environments/`: upload an environment bundle
//! ([`crate::environments`]), see what it would change, apply it.
//!
//! Who may apply which part (D039): the build parts (files, design
//! tokens, forms made in the admin) need a developer, admin or
//! super-admin; the operating parts (flags, redirects, workflow
//! definitions) an admin or super-admin; content needs rights to create
//! and edit each type it writes. A passkey re-check within the last few
//! minutes comes first (D020). The checked bundle is kept for the same
//! account for a day, so the phone's apply needs no second upload.

use axum::extract::{Multipart, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::web::FormData;
use engine_auth::{Access, Action, FieldAccess, Session};
use minijinja::{Value, context};

use crate::Admin;
use crate::contrib::TypeRights;
use crate::environments::{self, Bundle, Change, Kind, Limits, Part, Plan, Site};

const HERE: &str = "/admin/environments/";

/// Held while a bundle is checked or applied.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// May the account use the page at all: some part it could apply.
pub(crate) fn may_use(a: &Admin, acc: &Access) -> bool {
    a.site_dir().is_some()
        && (acc.can_develop()
            || acc.can_operate()
            || a.store().registry().types().any(|t| {
                acc.role_can(&t.name, Action::Create) && acc.role_can(&t.name, Action::Edit)
            }))
}

/// The account's rights on the items here that `p` names.
async fn rights(a: &Admin, s: &Session, p: &Plan) -> anyhow::Result<TypeRights> {
    let named = p.changes.iter().filter_map(|c| c.item.as_ref());
    let here = named
        .filter_map(|(ty, id)| Some((ty.as_str(), (*id)?)))
        .collect();
    crate::contrib::rights_by_type(a, &s.access, here).await
}

/// The parts of `p` the account may not apply, in words. An item outside
/// its role's limits refuses the import; it is named only if the account
/// may see it.
fn refused_parts(s: &Session, p: &Plan, rights: &TypeRights) -> Vec<String> {
    let acc = &s.access;
    let mut out = Vec::new();
    if p.touches(Part::Build) && !acc.can_develop() {
        out.push(engine_core::i18n::t("admin-env-part-build", &[]));
    }
    if p.touches(Part::Config) && !acc.can_operate() {
        out.push(engine_core::i18n::t("admin-env-part-config", &[]));
    }
    for ty in &p.types {
        if !(acc.role_can(ty, Action::Create) && acc.role_can(ty, Action::Edit)) {
            out.push(ty.clone());
        }
    }
    for c in p.changes.iter().filter(|c| c.kind != Kind::Conflicting) {
        let Some((ty, Some(id))) = &c.item else {
            continue;
        };
        if out.contains(ty) || rights.can(ty, *id, Action::Edit) {
            continue;
        }
        out.push(match rights.can(ty, *id, Action::View) {
            true => c.what.clone(),
            false => ty.clone(),
        });
    }
    // Field by field too, as the forms and the other imports.
    for (ty, field, new) in &p.writes {
        let right = if *new { Action::Create } else { Action::Edit };
        if !out.contains(ty) && acc.field(ty, field, right) != FieldAccess::Write {
            let name = format!("{ty}.{field}");
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

/// Whether the account may read `c` of the difference: it names what this
/// site has (files, flags, redirects, items).
fn may_read(acc: &Access, p: &Plan, rights: &TypeRights, c: &Change) -> bool {
    match c.part {
        Part::Build => acc.can_develop(),
        Part::Config => acc.can_operate(),
        Part::Content => {
            p.named.iter().all(|t| acc.role_can(t, Action::View))
                && match &c.item {
                    Some((ty, Some(id))) => rights.can(ty, *id, Action::View),
                    _ => true,
                }
        }
    }
}

fn site<'a>(a: &'a Admin) -> Option<Site<'a>> {
    Some(Site {
        store: a.store(),
        dir: a.site_dir()?,
        #[cfg(feature = "media")]
        media: a.media(),
    })
}

fn page(a: &Admin, s: &Session, status: StatusCode, ctx: Value) -> Response {
    a.page(
        status,
        "admin/environments.html",
        a.base(s, &engine_core::i18n::t("admin-env-title", &[])),
        ctx,
    )
}

fn form_ctx(error: Option<String>) -> Value {
    context! { form => true, error, max_mib => Limits::for_machine().max_bytes / (1024 * 1024) }
}

/// The page's gate: signed in, may use it, a fresh passkey check.
async fn gate(a: &Admin, headers: &HeaderMap, uri: &Uri) -> Result<Session, Box<Response>> {
    let s = a.require(headers, uri).await?;
    if !may_use(a, &s.access) {
        return Err(Box::new(
            a.forbidden(&s, &engine_core::i18n::t("admin-env-forbidden", &[])),
        ));
    }
    if let Some(r) = Admin::change_recheck(&s, HERE) {
        return Err(Box::new(r));
    }
    Ok(s)
}

/// `GET /admin/environments/`
pub(crate) async fn form(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    match gate(&a, &headers, &uri).await {
        Ok(s) => page(&a, &s, StatusCode::OK, form_ctx(None)),
        Err(r) => *r,
    }
}

fn diff_ctx(acc: &Access, p: &Plan, rights: &TypeRights) -> Vec<Value> {
    let mut changes = p.changes.clone();
    changes.retain(|c| may_read(acc, p, rights, c));
    changes.sort_by_key(|c| (c.kind, c.part));
    changes
        .iter()
        .map(|c| {
            context! {
                kind => c.kind.as_str(),
                kind_label => engine_core::i18n::t(&format!("admin-env-{}", c.kind.as_str()), &[]),
                part => engine_core::i18n::t(&format!("admin-env-part-{}", match c.part {
                    Part::Build => "build", Part::Config => "config", Part::Content => "content",
                }), &[]),
                what => c.what, note => c.note,
            }
        })
        .collect()
}

/// `POST /admin/environments/` (multipart: `_csrf`, `file`): check the
/// bundle and show the diff.
pub(crate) async fn preview(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    mp: Multipart,
) -> Response {
    let s = match gate(&a, &headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let limits = Limits::for_machine();
    let (body, token) =
        crate::translation_files::read_upload(mp, limits.max_bytes, "admin-env-choose").await;
    let form = FormData(vec![("_csrf".into(), token)]);
    if !engine_auth::web::csrf_ok(&s, &headers, &form) {
        return engine_auth::web::forbidden_csrf(a.ui());
    }
    let bad = |e: String| page(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, form_ctx(Some(e)));
    let body = match body {
        Ok(b) => b,
        Err(e) => return bad(e),
    };
    // One bundle at a time: unpacked, it takes several times its size.
    let _one = ONE.lock().await;
    let Some(site) = site(&a) else {
        return bad(engine_core::i18n::t("admin-env-forbidden", &[]));
    };
    let b = match Bundle::read(&body, &limits) {
        Ok(b) => b,
        Err(e) => return bad(e),
    };
    let p = match environments::plan(&site, &b, false).await {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let on = match rights(&a, &s, &p).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let refused = refused_parts(&s, &p, &on);
    let pending = engine_content::lifecycle::random_hex(16);
    if refused.is_empty() && p.acts() {
        let db = a.store().db();
        let kept = async {
            engine_db::query(
                "DELETE FROM engine_bundle_imports
                 WHERE created_at < now() - interval '1 day' OR user_id = $1",
            )
            .bind(s.user.id)
            .execute(db)
            .await?;
            engine_db::query(
                "INSERT INTO engine_bundle_imports (token, user_id, body) VALUES ($1, $2, $3)",
            )
            .bind(pending.as_str())
            .bind(s.user.id)
            .bind(&body)
            .execute(db)
            .await
        }
        .await;
        if let Err(e) = kept {
            return a.error(&s, e);
        }
    }
    let m = &b.manifest;
    page(
        &a,
        &s,
        StatusCode::OK,
        context! {
            preview => true,
            token => pending,
            source => m.source, made => m.created_at, engine => m.engine,
            added => p.count(Kind::Added), changed => p.count(Kind::Changed),
            removed => p.count(Kind::Removed), conflicting => p.count(Kind::Conflicting),
            refused => refused.join(", "),
            acts => p.acts(),
            changes => diff_ctx(&s.access, &p, &on),
        },
    )
}

/// `POST /admin/environments/apply/` (`token`, `overwrite`): apply it.
pub(crate) async fn apply(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !may_use(&a, &s.access) {
        return a.forbidden(&s, &engine_core::i18n::t("admin-env-forbidden", &[]));
    }
    if let Some(r) = Admin::change_recheck(&s, HERE) {
        return r;
    }
    let bad = |e: String| page(&a, &s, StatusCode::UNPROCESSABLE_ENTITY, form_ctx(Some(e)));
    let _one = ONE.lock().await;
    let token = form.get("token").unwrap_or_default().to_string();
    let overwrite = form.get("overwrite").is_some_and(|v| !v.is_empty());
    // Taken at once: a second apply of the same upload finds nothing.
    let body: Option<Vec<u8>> = match engine_db::query(
        "DELETE FROM engine_bundle_imports WHERE token = $1 AND user_id = $2 \
         AND created_at > now() - interval '1 day' RETURNING body",
    )
    .bind(token.as_str())
    .bind(s.user.id)
    .scalar_opt(a.store().db())
    .await
    {
        Ok(b) => b,
        Err(e) => return a.error(&s, e),
    };
    let Some(body) = body else {
        return bad(engine_core::i18n::t("admin-env-gone", &[]));
    };
    let Some(site) = site(&a) else {
        return bad(engine_core::i18n::t("admin-env-forbidden", &[]));
    };
    let b = match Bundle::read(&body, &Limits::for_machine()) {
        Ok(b) => b,
        Err(e) => return bad(e),
    };
    let mut p = match environments::plan(&site, &b, overwrite).await {
        Ok(p) => p,
        Err(e) => return bad(e),
    };
    let on = match rights(&a, &s, &p).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let refused = refused_parts(&s, &p, &on);
    if !refused.is_empty() {
        return a.forbidden(&s, &refused.join(", "));
    }
    let limit = |ty: &String| Some((ty.clone(), s.access.limit(ty)?.clone()));
    p.within = p.types.iter().filter_map(limit).collect();
    let batch = engine_content::lifecycle::random_hex(8);
    let actor = Admin::actor(&s, &headers).with_batch(batch);
    let what = format!("from {} ({})", b.manifest.source, b.manifest.created_at);
    let done = match environments::apply(&site, p, &actor, &what).await {
        Ok(d) => d,
        Err(e) => return bad(format!("{e:#}. Nothing was imported.")),
    };
    if let Some(dir) = a.output()
        && let Err(e) = engine_content::redirects::Redirects::new(a.store().db().clone())
            .write_file(dir)
            .await
    {
        eprintln!("admin: writing the redirect file: {e:#}");
    }
    let to = match done.release {
        Some(id) => format!("/admin/releases/{id}/"),
        None => HERE.to_string(),
    };
    let key = if done.restart {
        "admin-env-applied-restart"
    } else {
        "admin-env-applied"
    };
    a.flash_to(&to, engine_core::flash::Flash::success(key))
}
