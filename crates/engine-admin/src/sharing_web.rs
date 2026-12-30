//! `/admin/sharing/` (spec v1.2, D055): what this site offers to its
//! organisation's other sites, the libraries it can subscribe to, and the
//! items it holds from them; and, per item, the library's values beside
//! this site's, with the overrides.
//!
//! Offering and subscribing are the site's admins' (admin, super-admin;
//! a passkey re-check within the last few minutes, D020): they decide
//! what leaves the site and what may come in. Overriding a field is an
//! edit of the item, so it needs the right to edit it.

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::web::FormData;
use engine_auth::{Access, Action, FieldAccess, Session};
use engine_content::store::{Key, SaveError};
use engine_core::flash::Flash;
use engine_core::i18n::t;
use minijinja::{Value, context};
use serde::Deserialize;
use serde_json::Value as Json;

use crate::content::{edit_url, narrowed_pub, title_of};
use crate::{Admin, PER_PAGE, Pager, Refusal};

const HERE: &str = "/admin/sharing/";

pub(crate) fn item_url(ty: &str, id: i64) -> String {
    format!("{HERE}{ty}/{id}/")
}

/// The admins of the site, and whoever's role sees some type.
pub(crate) fn may_use(a: &Admin, acc: &Access) -> bool {
    a.sharing().is_some() && (acc.can_operate() || !visible(a, acc).is_empty())
}

fn visible(a: &Admin, acc: &Access) -> Vec<String> {
    let reg = a.store().registry();
    reg.types()
        .filter(|t| acc.role_can(&t.name, Action::View))
        .map(|t| t.name.clone())
        .collect()
}

#[derive(Deserialize, Default)]
pub(crate) struct PageQ {
    page: Option<i64>,
}

/// `GET /admin/sharing/`
pub(crate) async fn page(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<PageQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !may_use(&a, &s.access) {
        return a.forbidden(&s, &t("admin-share-forbidden", &[]));
    }
    match show(&a, &s, q.page.unwrap_or(1)).await {
        Ok(ctx) => a.page(
            StatusCode::OK,
            "admin/sharing.html",
            a.base(&s, &t("admin-share-title", &[])),
            ctx,
        ),
        Err(e) => a.error(&s, e),
    }
}

async fn show(a: &Admin, s: &Session, page: i64) -> anyhow::Result<Value> {
    let db = a.store().db();
    let reg = a.store().registry();
    let label = |ty: &str| reg.get(ty).map_or(ty.to_string(), |t| t.label.clone());
    let operate = s.access.can_operate();
    let (organisation, offering, ready): (Option<String>, bool, Option<String>) = engine_db::query(
        "SELECT organisation, offering, to_char(bundle_at AT TIME ZONE 'UTC',
                'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') FROM engine_share_site",
    )
    .fetch_one(db)
    .await?;
    let mut offers: Vec<Value> = Vec::new();
    let mut libraries: Vec<Value> = Vec::new();
    if operate {
        let rows: Vec<(String, String)> = engine_db::query(
            "SELECT item_type, slug FROM engine_share_offers ORDER BY item_type, slug",
        )
        .fetch_all(db)
        .await?;
        offers = rows
            .into_iter()
            .map(|(ty, slug)| context! { ty, slug, label => label(&ty) })
            .collect();
        type Row = (
            String,
            String,
            bool,
            bool,
            bool,
            Option<String>,
            Option<String>,
            Json,
        );
        let rows: Vec<Row> = engine_db::query(
            "SELECT cell::text, name, offered, subscribed_at IS NOT NULL,
                    COALESCE(l.public_key = offered_key
                        AND l.organisation IS NOT DISTINCT FROM s.organisation, false),
                    to_char(imported_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    error, notes
             FROM engine_share_libraries l CROSS JOIN engine_share_site s
             WHERE offered OR subscribed_at IS NOT NULL ORDER BY name",
        )
        .fetch_all(db)
        .await?;
        libraries = rows
            .into_iter()
            .map(
                |(cell, name, offered, subscribed, agreed, imported, error, notes)| {
                    context! { cell, name, offered, subscribed, agreed, imported, error, notes }
                },
            )
            .collect();
    }
    let types = visible(a, &s.access);
    // Of the types the role is limited in, the copies its limits cover.
    let limited: Vec<String> = types
        .iter()
        .filter(|t| s.access.limit(t).is_some())
        .cloned()
        .collect();
    let mut covered: (Vec<String>, Vec<i64>) = Default::default();
    if !limited.is_empty() {
        let copies: Vec<(String, i64)> = engine_db::query(
            "SELECT item_type, item_id FROM engine_share_items WHERE item_type = ANY ($1)",
        )
        .bind(limited.clone())
        .fetch_all(db)
        .await?;
        let of = copies.iter().map(|(t, i)| (t.as_str(), *i)).collect();
        let rights = crate::contrib::rights_by_type(a, &s.access, of).await?;
        covered = copies
            .into_iter()
            .filter(|(t, i)| rights.can(t, *i, Action::View))
            .unzip();
    }
    let total: i64 = engine_db::query(
        "SELECT count(*) FROM engine_share_items i WHERE i.item_type = ANY ($1)
             AND (i.item_type <> ALL ($2) OR EXISTS (SELECT 1
                 FROM unnest($3::text[], $4::bigint[]) c(t, id)
                 WHERE c.t = i.item_type AND c.id = i.item_id))",
    )
    .bind(types.clone())
    .bind(limited.clone())
    .bind(covered.0.clone())
    .bind(covered.1.clone())
    .scalar(db)
    .await?;
    let pager = Pager::new(page, total, |p| format!("{HERE}?page={p}"));
    type Row = (String, String, String, i64, String, i32, i32, bool);
    let rows: Vec<Row> = engine_db::query(
        "SELECT i.item_type, i.slug, i.locale, i.item_id, l.name,
                cardinality(i.overrides), cardinality(i.conflicts), i.withdrawn
         FROM engine_share_items i JOIN engine_share_libraries l ON l.cell = i.library
         WHERE i.item_type = ANY ($1)
             AND (i.item_type <> ALL ($4) OR EXISTS (SELECT 1
                 FROM unnest($5::text[], $6::bigint[]) c(t, id)
                 WHERE c.t = i.item_type AND c.id = i.item_id))
         ORDER BY cardinality(i.conflicts) DESC, i.item_type, i.slug, i.locale
         LIMIT $2 OFFSET $3",
    )
    .bind(types)
    .bind(PER_PAGE)
    .bind(pager.offset())
    .bind(limited)
    .bind(covered.0)
    .bind(covered.1)
    .fetch_all(db)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(
            |(ty, slug, locale, id, library, overrides, conflicts, withdrawn)| {
                context! {
                    url => item_url(&ty, id), label => label(&ty), slug, locale, library,
                    overrides, conflicts, withdrawn,
                }
            },
        )
        .collect();
    let types: Vec<Value> = reg
        .types()
        .map(|t| context! { name => t.name, label => t.label })
        .collect();
    Ok(context! {
        organisation, offering, ready, offers, libraries, items, types, operate, pager,
    })
}

/// `POST /admin/sharing/`: what this site offers and subscribes to.
pub(crate) async fn act(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if a.sharing().is_none() || !s.access.can_operate() {
        return a.forbidden(&s, &t("admin-share-forbidden", &[]));
    }
    if let Some(r) = Admin::change_recheck(&s, HERE) {
        return r;
    }
    match change(&a, &s, &headers, &form).await {
        Ok(f) => a.flash_to(HERE, f),
        Err(e) => a.error(&s, e),
    }
}

async fn change(
    a: &Admin,
    s: &Session,
    headers: &HeaderMap,
    form: &FormData,
) -> anyhow::Result<Flash> {
    let get = |k: &str| form.get(k).unwrap_or_default().trim().to_string();
    let (ty, slug, cell) = (get("type"), get("slug"), get("library"));
    let refused = |key: &str| Ok(Flash::error(t(key, &[])));
    let mut tx = a.store().db().begin().await?;
    let (sql, args, note): (&str, Vec<String>, String) = match get("op").as_str() {
        "offer-on" => (
            "UPDATE engine_share_site SET offering = true, seen = '' WHERE NOT offering",
            vec![],
            "offers shared content as a library".into(),
        ),
        "offer-off" => (
            "UPDATE engine_share_site SET offering = false, seen = '', digest = '',
                bundle = NULL, bundle_sha256 = NULL, bundle_at = NULL WHERE offering",
            vec![],
            "stopped offering shared content".into(),
        ),
        "share" => {
            let Some(def) = a.store().registry().get(&ty) else {
                return refused("admin-share-no-type");
            };
            if !slug.is_empty() {
                let key = Key::Slug(slug.clone());
                if a.store().get(&def.name, &key, None).await?.is_none() {
                    return refused("admin-share-no-item");
                }
            }
            (
                "INSERT INTO engine_share_offers (item_type, slug, added_by) VALUES ($1, $2, $3)
                 ON CONFLICT DO NOTHING",
                vec![ty.clone(), slug.clone(), s.user.email.clone()],
                format!("shares {ty}/{slug}"),
            )
        }
        "unshare" => (
            "DELETE FROM engine_share_offers WHERE item_type = $1 AND slug = $2",
            vec![ty.clone(), slug.clone()],
            format!("no longer shares {ty}/{slug}"),
        ),
        // Also how an admin accepts a library's new key or organisation.
        "subscribe" => (
            "UPDATE engine_share_libraries l SET subscribed_at = now(), subscribed_by = $2,
                public_key = l.offered_key, organisation = s.organisation, again = l.seq > 0,
                failed_seq = 0, error = NULL
             FROM engine_share_site s
             WHERE l.cell::text = $1 AND l.offered AND s.organisation IS NOT NULL",
            vec![cell.clone(), s.user.email.clone()],
            format!("subscribed to the library {cell}"),
        ),
        "again" => (
            "UPDATE engine_share_libraries SET again = true, failed_seq = 0, error = NULL
             WHERE cell::text = $1 AND subscribed_at IS NOT NULL",
            vec![cell.clone()],
            format!("asked for the library {cell} again"),
        ),
        _ => return refused("admin-share-gone"),
    };
    let mut q = engine_db::query(sql);
    for x in &args {
        q = q.bind(x);
    }
    if q.execute(&mut tx).await? == 0 {
        return refused("admin-share-gone");
    }
    let actor = Admin::actor(s, headers);
    crate::sharing::audit(&mut tx, "sharing", "site", note, &actor).await?;
    tx.commit().await?;
    Ok(Flash::success(t("admin-share-saved", &[])))
}

/// The signed-in session with its rights on the copy, which it may see.
async fn gate_item(
    a: &Admin,
    s: Session,
    ty: &str,
    id: i64,
) -> Result<(Session, engine_content::types::TypeDef), Refusal> {
    let Some(def) = a
        .store()
        .registry()
        .get(ty)
        .filter(|_| a.sharing().is_some())
        .cloned()
    else {
        return Err(Box::new(a.not_found(&s)));
    };
    let s = narrowed_pub(a, s, &def, id).await?;
    Ok((s, def))
}

/// A value of the comparison: short enough for a card on a phone.
fn shown(v: Option<&Json>) -> String {
    let text = match v {
        None | Some(Json::Null) => return t("admin-share-empty", &[]),
        Some(Json::String(s)) if s.is_empty() => return t("admin-share-empty", &[]),
        Some(Json::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    match text.char_indices().nth(400) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text,
    }
}

/// `GET /admin/sharing/{type}/{id}/`: the library's values beside ours.
pub(crate) async fn item(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let (s, def) = match gate_item(&a, s, &ty, id).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let found = async {
        let c = crate::sharing::copy_view(a.store(), &ty, id).await?;
        let w = a.store().working(&ty, &Key::Id(id)).await?;
        anyhow::Ok(c.zip(w))
    };
    let (c, w) = match found.await {
        Ok(Some(x)) => x,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let draft = w.draft();
    // The same form as the library's values: relations by slug, files by
    // hash.
    let mut media = std::collections::BTreeMap::new();
    let mine = match crate::environments::portable(a.store(), &def, draft, &mut media, false).await
    {
        Ok(m) => m,
        Err(e) => return a.error(&s, e),
    };
    let may_edit = s.access.can(&ty, Action::Edit);
    let fields: Vec<Value> = def
        .fields
        .iter()
        .filter(|f| c.fields.contains_key(&f.name))
        .filter(|f| s.access.field(&ty, &f.name, Action::View) != FieldAccess::None)
        .map(|f| {
            let (theirs, ours) = (c.fields.get(&f.name), mine.get(&f.name));
            context! {
                name => f.name, label => crate::forms::label_of(f),
                library => shown(theirs), here => shown(ours),
                same => theirs.unwrap_or(&Json::Null) == ours.unwrap_or(&Json::Null),
                overridden => c.overrides.contains(&f.name),
                conflict => c.conflicts.contains(&f.name),
            }
        })
        .collect();
    let title = title_of(&def, draft);
    a.page(
        StatusCode::OK,
        "admin/sharing_item.html",
        a.base(&s, &title),
        context! {
            name => title, library => c.library, withdrawn => c.withdrawn, fields, may_edit,
            conflicts => c.conflicts.len(),
            version => draft.version, action => item_url(&ty, id), edit => edit_url(&ty, id),
        },
    )
}

/// `POST /admin/sharing/{type}/{id}/`: override a field, keep this site's
/// value, or take the library's.
pub(crate) async fn item_act(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let (s, _) = match gate_item(&a, s, &ty, id).await {
        Ok(x) => x,
        Err(r) => return *r,
    };
    let field = form.get("field").unwrap_or_default().to_string();
    // The role's own right to the field; that it is held is what changes.
    if !s.access.can(&ty, Action::Edit) || !s.access.role_may_write(&ty, &field) {
        return a.forbidden(&s, &t("admin-share-forbidden-field", &[]));
    }
    let Some(sharing) = a.sharing() else {
        return a.not_found(&s);
    };
    let actor = Admin::actor(&s, &headers);
    let back = item_url(&ty, id);
    let done = match form.get("op").unwrap_or_default() {
        "override" => sharing
            .override_field(&ty, id, &field, &actor)
            .await
            .map_err(SaveError::from),
        "keep" => sharing
            .keep_mine(&ty, id, &field, &actor)
            .await
            .map_err(SaveError::from),
        "library" => {
            let version = form.get("version").and_then(|v| v.parse().ok());
            let within = s.access.limit(&ty).cloned();
            sharing
                .use_library(&ty, id, version.unwrap_or(0), &field, within, &actor)
                .await
                .map(|()| true)
        }
        _ => Ok(false),
    };
    match done {
        Ok(true) => a.flash_to(&back, Flash::success(t("admin-share-saved", &[]))),
        Ok(false) => a.flash_to(&back, Flash::warning(t("admin-share-gone", &[]))),
        Err(SaveError::Other(e)) => a.error(&s, e),
        // Edited since the page was opened, or not valid here: said there.
        Err(e) => a.flash_to(&back, Flash::error(e.to_string())),
    }
}
