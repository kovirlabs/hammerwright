//! Content, revisions and taxonomy pages.

use crate::Refusal;
use std::collections::BTreeMap;

use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::web::{FormData, see_other, url_encode};
use engine_auth::{Access, Action, FieldAccess, Session};
use engine_content::scope::covers;
use engine_content::store::{
    Item, Key, ListQuery, SaveError, Saved, Status, Working, shown_version,
};
use engine_content::types::TypeDef;
use minijinja::{Value, context};
use serde::Deserialize;
use serde_json::Value as Json;

use crate::forms::{self, Parsed, Refused, Values};
use crate::{Admin, PER_PAGE, Pager};

pub(crate) fn title_of(t: &TypeDef, item: &Item) -> String {
    t.title_field
        .as_ref()
        .and_then(|f| item.fields.get(f))
        .and_then(Json::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| item.slug.clone())
}

pub(crate) fn staged_url(ty: &str, id: i64) -> String {
    format!("/admin/content/{ty}/{id}/staged/")
}

pub(crate) fn edit_url(ty: &str, id: i64) -> String {
    format!("/admin/content/{ty}/{id}/")
}

/// Choices for relation fields: every item of each target type.
async fn relation_options(
    a: &Admin,
    t: &TypeDef,
    access: &Access,
) -> anyhow::Result<BTreeMap<String, Vec<(String, String)>>> {
    let mut out = BTreeMap::new();
    for f in &t.fields {
        let Some(to) = f.to.as_deref() else { continue };
        if out.contains_key(to) || access.field(&t.name, &f.name, Action::View) == FieldAccess::None
        {
            continue;
        }
        let Some(tt) = a.store().registry().get(to) else {
            continue;
        };
        let items = a
            .store()
            .list(
                to,
                &ListQuery {
                    status: None,
                    limit: Some(500),
                    order: "title".into(),
                    granted: crate::contrib::limited_to(tt, access),
                    ..Default::default()
                },
            )
            .await?;
        let opts = items
            .iter()
            .map(|i| {
                let mut label = title_of(tt, i);
                if i.status == Status::Draft {
                    label.push_str(" (draft)");
                }
                (i.id.to_string(), label)
            })
            .collect();
        out.insert(to.to_string(), opts);
    }
    #[cfg(feature = "media")]
    if let Some(m) = a.media()
        && t.fields
            .iter()
            .any(|f| f.kind == engine_content::types::FieldKind::Media)
    {
        let files = m.list(false, None, 500, 0).await?;
        let opts = files
            .iter()
            .map(|f| {
                let what = [&f.title, &f.alt, &f.name]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .unwrap_or(&f.name);
                let mut label = format!("#{} {what}", f.id);
                if let Some(flag) = crate::media::flag(f) {
                    label.push_str(&format!(" ({flag})"));
                }
                (f.id.to_string(), label)
            })
            .collect();
        out.insert(crate::forms::MEDIA_OPTIONS.to_string(), opts);
    }
    Ok(out)
}

pub(crate) async fn dashboard(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let mut types = Vec::new();
    for t in a.store().registry().types() {
        if !s.access.role_can(&t.name, Action::View) {
            continue;
        }
        let granted = crate::contrib::granted(t, &s.access, "view");
        let all = ListQuery {
            status: None,
            granted: granted.clone(),
            ..Default::default()
        };
        let drafts = ListQuery {
            status: Some(Status::Draft),
            granted,
            ..Default::default()
        };
        let (n, d) = match (
            a.store().count(&t.name, &all).await,
            a.store().count(&t.name, &drafts).await,
        ) {
            (Ok(n), Ok(d)) => (n, d),
            (Err(e), _) | (_, Err(e)) => return a.error(&s, e),
        };
        types.push(context! {
            name => t.name, label => t.label, singleton => t.singleton, count => n, drafts => d,
            can_create => s.access.role_can(&t.name, Action::Create),
        });
    }
    a.page(
        StatusCode::OK,
        "admin/dashboard.html",
        a.base(&s, "Admin"),
        context! { types },
    )
}

/// The session with its rights on item `id` (its object grants added,
/// `roles`), if it may see that item; else "not found".
/// [`narrowed`], for the translations screens.
pub(crate) async fn narrowed_pub(
    a: &Admin,
    s: Session,
    t: &TypeDef,
    id: i64,
) -> Result<Session, Refusal> {
    narrowed(a, s, t, id).await
}

async fn narrowed(a: &Admin, s: Session, t: &TypeDef, id: i64) -> Result<Session, Refusal> {
    let s = match crate::contrib::narrow(a, s, &t.name, id).await {
        Ok(s) => s,
        Err(b) => {
            let (s, e) = *b;
            return Err(Box::new(a.error(&s, e)));
        }
    };
    if !s.access.can(&t.name, Action::View) {
        return Err(Box::new(a.not_found(&s)));
    }
    // A library's fields are read-only until they are overridden (D055).
    match engine_content::shared::held(a.store().db(), &t.name, id).await {
        Ok(None) => Ok(s),
        Ok(Some(h)) => {
            let mut s = s;
            s.access = s.access.holding(&t.name, h.fields);
            Ok(s)
        }
        Err(e) => Err(Box::new(a.error(&s, e))),
    }
}

/// The type named in the path, if the user may view it.
fn viewable<'a>(a: &'a Admin, s: &Session, ty: &str) -> Result<&'a TypeDef, Refusal> {
    match a.store().registry().get(ty) {
        Some(t) if s.access.can_some(&t.name, Action::View) => Ok(t),
        Some(_) => Err(Box::new(a.forbidden(s, &format!("see {ty} items")))),
        None => Err(Box::new(a.not_found(s))),
    }
}

pub(crate) async fn list(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(ty): Path<String>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    if t.singleton {
        return match a.store().singleton(&t.name).await {
            Ok(Some(i)) => see_other(&edit_url(&ty, i.id)),
            Ok(None) => see_other(&format!("/admin/content/{ty}/new/")),
            Err(e) => a.error(&s, e),
        };
    }
    let f = crate::contrib::ListFilters::from_pairs(&t, &pairs, &s.access);
    let mut lq = f.query(&t, &s.access);
    lq.order = "updated".into();
    let total = match a.store().count(&t.name, &lq).await {
        Ok(n) => n,
        Err(e) => return a.error(&s, e),
    };
    let href = |p: i64| format!("/admin/content/{ty}/?{}", f.query_string(Some(p)));
    let pager = Pager::new(f.page, total, href);
    lq.limit = Some(PER_PAGE);
    lq.offset = pager.offset();
    let items = match a.store().list(&t.name, &lq).await {
        Ok(i) => i,
        Err(e) => return a.error(&s, e),
    };
    let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
    let staged = match a.store().staged_versions(&t.name, &ids).await {
        Ok(x) => x,
        Err(e) => return a.error(&s, e),
    };
    let grants = match crate::contrib::item_grants(&a, &s.access, &t.name, &ids).await {
        Ok(g) => g,
        Err(e) => return a.error(&s, e),
    };
    let back = format!("/admin/content/{ty}/?{}", f.query_string(None));
    let rows: Vec<Value> = items
        .iter()
        .map(|i| {
            let acc = s
                .access
                .for_item(
                    &t.name,
                    grants.get(&i.id).copied().unwrap_or_default(),
                    |scope| covers(scope, &t, i),
                );
            let values = forms::item_values(&t, i);
            let cols: Vec<Value> = t
                .admin_list
                .iter()
                .filter_map(|n| t.field(n))
                .filter(|fd| crate::contrib::may_see(&t, &s.access, &fd.name))
                .map(|fd| {
                    // The roles decide the columns; a cell this item's
                    // rights do not show stays empty.
                    let v = if acc.field(&t.name, &fd.name, Action::View) == FieldAccess::None {
                        &Json::Null
                    } else {
                        values.get(&fd.name).unwrap_or(&Json::Null)
                    };
                    let editable = acc.can(&t.name, Action::Edit)
                        && acc.field(&t.name, &fd.name, Action::Edit) == FieldAccess::Write
                        && crate::contrib::inline_kind(fd.kind);
                    context! {
                        name => fd.name, label => forms::label_of(fd),
                        value => crate::contrib::cell_text(fd, v),
                        editable,
                        href => format!("/admin/content/{ty}/{}/field/{}/?back={}", i.id, fd.name, url_encode(&back)),
                    }
                })
                .collect();
            context! {
                id => i.id, title => title_of(&t, i), slug => i.slug, status => i.status.as_str(),
                staged => i.status == Status::Published && staged.contains_key(&i.id),
                version => i.version, updated_at => i.updated_at, edit => edit_url(&ty, i.id),
                url => a.site().item_path(i), cols, locale => i.locale,
            }
        })
        .collect();
    let columns: Vec<Value> = t
        .admin_list
        .iter()
        .filter_map(|n| t.field(n))
        .filter(|fd| crate::contrib::may_see(&t, &s.access, &fd.name))
        .map(|fd| context! { name => fd.name, label => forms::label_of(fd) })
        .collect();
    // Everybody who ever made an item: not for a role that sees only some.
    let authors = match s.access.limit(&t.name) {
        Some(_) => Vec::new(),
        None => a.store().creators(&t.name).await.unwrap_or_default(),
    };
    let filter_fields = crate::contrib::filter_fields(&a, &t, &s.access, &f).await;
    let set_fields: Vec<Value> = t
        .fields
        .iter()
        .filter(|fd| crate::contrib::inline_kind(fd.kind))
        .filter(|fd| {
            s.access.field(&t.name, &fd.name, Action::Edit) == FieldAccess::Write
                || !s.access.objects.is_empty()
        })
        .map(|fd| context! { name => fd.name, label => forms::label_of(fd) })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/list.html",
        a.base(&s, &t.label),
        context! {
            ty => context! { name => t.name, label => t.label },
            rows, pager, columns,
            q => f.search.clone().unwrap_or_default(),
            status => match f.archived {
                true => Some("archived"),
                false => f.status.map(|x| x.as_str()),
            },
            author => f.author.clone().unwrap_or_default(),
            authors, filter_fields, set_fields,
            filtered => f.is_filtered(),
            // A translatable type: its items' languages, and the filter.
            locales => t.translatable.then(|| a.store().registry().locales().list().iter()
                .map(|l| context! { tag => l.tag.as_ref(), name => l.name.clone() })
                .collect::<Vec<_>>()),
            locale => f.locale.clone(),
            back,
            export => format!("/admin/content/{ty}/export.csv?{}", f.query_string(None)),
            can_create => s.access.role_can(&t.name, Action::Create),
            can_bulk => [Action::Edit, Action::Publish, Action::Delete]
                .iter()
                .any(|x| s.access.can_some(&t.name, *x)),
            can_import => s.access.role_can(&t.name, Action::Create) || s.access.role_can(&t.name, Action::Edit),
            notice => pairs.iter().find(|(k, _)| k == "notice").map(|(_, v)| v.clone()),
        },
    )
}

/// What a form edits.
#[derive(Clone, Copy)]
enum Editing<'w> {
    New,
    /// The item's own row (for a published item, the live page).
    Row(&'w Working),
    /// The draft staged over it (which must exist).
    Staged(&'w Working),
}

impl<'w> Editing<'w> {
    fn working(self) -> Option<&'w Working> {
        match self {
            Editing::New => None,
            Editing::Row(w) | Editing::Staged(w) => Some(w),
        }
    }

    fn staged(self) -> bool {
        matches!(self, Editing::Staged(_))
    }

    fn item(self) -> Option<&'w Item> {
        match self {
            Editing::New => None,
            Editing::Row(w) => Some(&w.live),
            Editing::Staged(w) => Some(w.staged.as_ref().map_or(&w.live, |s| &s.item)),
        }
    }
}

/// Render the edit (or new) form.
#[allow(clippy::too_many_arguments)]
async fn form_page(
    a: &Admin,
    s: &Session,
    t: &TypeDef,
    editing: Editing<'_>,
    values: &Values,
    version: Option<i32>,
    errors: &BTreeMap<String, String>,
    status: StatusCode,
    extra: Value,
) -> Response {
    let (item, working) = (editing.item(), editing.working());
    let action = if item.is_some() {
        Action::Edit
    } else {
        Action::Create
    };
    let rel = match relation_options(a, t, &s.access).await {
        Ok(r) => r,
        Err(e) => return a.error(s, e),
    };
    let archived = match item {
        Some(i) => match a.store().archived(&t.name, &[i.id]).await {
            Ok(mut m) => m.remove(&i.id),
            Err(e) => return a.error(s, e),
        },
        None => None,
    };
    let mut fields = forms::views(
        a.store().registry(),
        t,
        &s.access,
        action,
        values,
        errors,
        &rel,
    );
    // An archived item is shown, and changed only once it is restored.
    let editable = s.access.can(&t.name, action) && archived.is_none();
    if archived.is_some() {
        for f in &mut fields {
            f.access = "read";
        }
    }
    let may_publish = s.access.can(&t.name, Action::Publish);
    let archive = working
        .filter(|_| archived.is_some() || (may_publish && !t.singleton))
        .map(|w| {
            context! {
                at => archived.as_ref().map(|x| x.at.clone()),
                by => archived.as_ref().and_then(|x| x.by.clone()),
                allowed => may_publish,
                version => w.draft().version,
                published => w.live.status == Status::Published,
                staged => w.is_staged(),
                url => format!("{}archive/", edit_url(&t.name, w.live.id)),
            }
        });
    let form_status = values
        .get("_status")
        .and_then(Json::as_str)
        .or(item.map(|i| i.status.as_str()))
        .unwrap_or("draft");
    let title = match item {
        Some(i) => format!("{}: {}", t.label, title_of(t, i)),
        None => format!("New {}", t.label.to_lowercase()),
    };
    #[cfg(feature = "workflow")]
    let workflow = match working {
        Some(w) => match crate::workflow::item_state(a, s, &t.name, w).await {
            Ok(v) => Some(v),
            Err(e) => return a.error(s, e),
        },
        None => None,
    };
    #[cfg(not(feature = "workflow"))]
    let workflow: Option<Value> = None;
    let shared = match item {
        Some(i) => match crate::sharing::copy_view(a.store(), &t.name, i.id).await {
            Ok(c) => c.map(|c| {
                context! {
                    library => c.library, conflicts => c.conflicts.len(),
                    withdrawn => c.withdrawn,
                    url => crate::sharing_web::item_url(&t.name, i.id),
                }
            }),
            Err(e) => return a.error(s, e),
        },
        None => None,
    };
    let translations = match item {
        Some(i) => match crate::translations::panel(a, s, t, i).await {
            Ok(p) => p,
            Err(e) => return a.error(s, e),
        },
        None => None,
    };
    #[cfg(feature = "workflow")]
    let can_preview = a.preview().is_some();
    #[cfg(not(feature = "workflow"))]
    let can_preview = false;
    // The draft staged over the live version (D053), on both forms.
    let staged = working.and_then(|w| {
        let d = w.staged.as_ref()?;
        Some(context! {
            version => d.item.version, base => d.base, live => w.live.version,
            published => w.live.status == Status::Published,
            moved => w.moved(), by => d.author, at => d.updated_at,
            url => staged_url(&t.name, w.live.id),
            can_preview,
        })
    });
    let holds = match item {
        Some(i) => {
            let target = engine_content::lifecycle::holds::Target::Item(t.name.clone(), i.id);
            let beside = crate::holds::beside(a, s, target).await;
            match (beside, a.store().held_drafts(&t.name, i.id).await) {
                (Ok(h), Ok(drafts)) => {
                    let url = format!("{}kept-drafts/", edit_url(&t.name, i.id));
                    Some(crate::merge(h, context! { drafts, drafts_url => url }))
                }
                (Err(e), _) | (_, Err(e)) => return a.error(s, e),
            }
        }
        None => None,
    };
    let ctx = context! {
        holds,
        archive,
        archived => archived.is_some(),
        ty => context! { name => t.name, label => t.label, singleton => t.singleton },
        item => item.map(|i| context! {
            id => i.id, slug => i.slug, status => i.status.as_str(), version => i.version,
            updated_at => i.updated_at,
            url => a.site().item_path(working.map_or(i, |w| &w.live)),
            locale => i.locale,
            locale_dir => i.locale.as_deref().map(|l| if engine_core::i18n::data::is_rtl(l) { "rtl" } else { "ltr" }),
        }),
        translations,
        shared,
        staged,
        // This form edits the staged draft, not the live page.
        on_staged => editing.staged(),
        // Saving stages; the page changes when it is published.
        live_page => working.is_some_and(|w| w.live.status == Status::Published),
        fields,
        version,
        slug => values.get("_slug").and_then(Json::as_str).map(str::to_string)
            .or(item.map(|i| i.slug.clone())),
        form_status,
        editable,
        can_publish => may_publish && archived.is_none(),
        can_delete => item.is_some() && s.access.can(&t.name, Action::Delete),
        workflow,
        visual_editor => cfg!(feature = "visual-editor")
            && t.fields.iter().any(|f| f.kind == engine_content::types::FieldKind::Blocks
                && s.access.field(&t.name, &f.name, Action::Edit) != FieldAccess::None),
        errors => errors.clone(),
        action_url => match item {
            Some(i) if editing.staged() => staged_url(&t.name, i.id),
            Some(i) => edit_url(&t.name, i.id),
            None => format!("/admin/content/{}/new/", t.name),
        },
    };
    a.page(
        status,
        "admin/edit.html",
        a.base(s, &title),
        crate::merge(ctx, extra),
    )
}

fn refused(a: &Admin, s: &Session, r: Refused) -> Response {
    let Refused::Forbidden(fields) = r;
    a.message(
        s,
        StatusCode::FORBIDDEN,
        "Not allowed",
        &format!(
            "Nothing was saved: your roles do not allow you to change {}.",
            fields
                .iter()
                .map(|f| format!("`{f}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    )
}

fn validation_errors(e: &engine_content::value::ValidationErrors) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    for (f, msg) in &e.0 {
        m.entry(f.clone()).or_insert_with(|| msg.clone());
    }
    m
}

#[derive(Deserialize, Default)]
pub(crate) struct NoticeQ {
    notice: Option<String>,
}

pub(crate) async fn new_form(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(ty): Path<String>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // A limited role creates inside its limits; the save checks the item.
    let mut s = s;
    s.access = s.access.for_new(&t.name);
    if !s.access.can(&t.name, Action::Create) {
        return a.forbidden(&s, &format!("create {} items", t.name));
    }
    if t.singleton
        && let Ok(Some(i)) = a.store().singleton(&t.name).await
    {
        return see_other(&edit_url(&ty, i.id));
    }
    form_page(
        &a,
        &s,
        &t,
        Editing::New,
        &Values::new(),
        None,
        &BTreeMap::new(),
        StatusCode::OK,
        context! {},
    )
    .await
}

pub(crate) async fn create(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(ty): Path<String>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // A limited role creates inside its limits; the save checks the item.
    let mut s = s;
    s.access = s.access.for_new(&t.name);
    if !s.access.can(&t.name, Action::Create) {
        return a.forbidden(&s, &format!("create {} items", t.name));
    }
    let reg = a.store().registry();
    let mut p = match forms::parse(reg, &t, &s.access, Action::Create, &form, None) {
        Ok(p) => p,
        Err(r) => return refused(&a, &s, r),
    };
    if p.changes.status == Some(Status::Published)
        && let Some(r) = a
            .publish_recheck(&s, &format!("/admin/content/{}/new/", t.name))
            .await
    {
        return r;
    }
    if let Some(st) = form.get("_status") {
        p.values.insert("_status".into(), Json::String(st.into()));
    }
    if let Some(sl) = form.get("_slug") {
        p.values.insert("_slug".into(), Json::String(sl.into()));
    }
    if p.action.is_some() {
        forms::apply_block_action(reg, &t, &s.access, Action::Create, &mut p, &form);
        return form_page(
            &a,
            &s,
            &t,
            Editing::New,
            &p.values,
            None,
            &p.errors,
            StatusCode::OK,
            context! {},
        )
        .await;
    }
    if !p.errors.is_empty() {
        return form_page(
            &a,
            &s,
            &t,
            Editing::New,
            &p.values,
            None,
            &p.errors,
            StatusCode::UNPROCESSABLE_ENTITY,
            context! {},
        )
        .await;
    }
    match a
        .store()
        .create(&t.name, &p.changes, &Admin::actor(&s, &headers))
        .await
    {
        Ok(item) => a.flash_to(
            &edit_url(&ty, item.id),
            engine_core::flash::Flash::success("Created."),
        ),
        Err(SaveError::Invalid(e)) => {
            form_page(
                &a,
                &s,
                &t,
                Editing::New,
                &p.values,
                None,
                &validation_errors(&e),
                StatusCode::UNPROCESSABLE_ENTITY,
                context! {},
            )
            .await
        }
        Err(e) => a.error(&s, e),
    }
}

async fn load_working(a: &Admin, s: &Session, t: &TypeDef, id: i64) -> Result<Working, Refusal> {
    match a.store().working(&t.name, &Key::Id(id)).await {
        Ok(Some(w)) => Ok(w),
        Ok(None) => Err(Box::new(a.not_found(s))),
        Err(e) => Err(Box::new(a.error(s, e))),
    }
}

fn current_values(t: &TypeDef, item: &Item) -> Values {
    let mut v = forms::item_values(t, item);
    v.insert("_status".into(), Json::String(item.status.as_str().into()));
    v
}

pub(crate) async fn edit_form(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    Query(q): Query<NoticeQ>,
) -> Response {
    edit_page(a, headers, uri, ty, id, q, false).await
}

/// `GET /admin/content/<type>/<id>/staged/`: the draft staged over a
/// published item's live version (D053).
pub(crate) async fn staged_form(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    Query(q): Query<NoticeQ>,
) -> Response {
    edit_page(a, headers, uri, ty, id, q, true).await
}

async fn edit_page(
    a: Admin,
    headers: HeaderMap,
    uri: Uri,
    ty: String,
    id: i64,
    q: NoticeQ,
    on_staged: bool,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // The item's own object grants (roles) join the roles' rights.
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let w = match load_working(&a, &s, &t, id).await {
        Ok(w) => w,
        Err(r) => return *r,
    };
    // Published or discarded meanwhile: the item's own form.
    if on_staged && w.staged.is_none() {
        return see_other(&edit_url(&ty, id));
    }
    // The draft that counts; `/staged/` also opens one left over an item
    // unpublished since.
    let editing = if on_staged || w.is_staged() {
        Editing::Staged(&w)
    } else {
        Editing::Row(&w)
    };
    let item = editing.item().unwrap_or(&w.live);
    form_page(
        &a,
        &s,
        &t,
        editing,
        &current_values(&t, item),
        Some(item.version),
        &BTreeMap::new(),
        StatusCode::OK,
        context! { notice => q.notice },
    )
    .await
}

/// One row of the conflict screen.
#[derive(serde::Serialize)]
struct ConflictRow {
    label: String,
    yours: String,
    theirs: String,
    /// The other editor changed this field too (yours and theirs both moved
    /// away from the version you started from).
    both: bool,
}

pub(crate) async fn save(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    if form.get("_action") == Some("unpublish") {
        return unpublish(a, headers, uri, ty, id, form).await;
    }
    save_to(a, headers, uri, ty, id, form, false).await
}

/// `_action` = `unpublish`: the page leaves the site; a draft staged over
/// it becomes the item's own (the form says so).
async fn unpublish(
    a: Admin,
    headers: HeaderMap,
    uri: Uri,
    ty: String,
    id: i64,
    form: FormData,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.can(&t.name, Action::Publish) {
        return a.forbidden(&s, &format!("unpublish {} items", t.name));
    }
    let tr = |id: &str| engine_core::i18n::t(id, &[]);
    let Some(version) = form.get("_version").and_then(|v| v.parse::<i32>().ok()) else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            &tr("admin-wf-form-incomplete"),
            &tr("admin-wf-reload-and-retry"),
        );
    };
    let ch = engine_content::store::Changes::default().status(Status::Draft);
    match a
        .store()
        .save(&t.name, id, version, &ch, &Admin::actor(&s, &headers))
        .await
    {
        Ok(_) => a.flash_to(
            &edit_url(&ty, id),
            engine_core::flash::Flash::success(tr("admin-unpublished-done")),
        ),
        Err(SaveError::Conflict { .. }) => a.message(
            &s,
            StatusCode::CONFLICT,
            &tr("admin-staged-conflict"),
            &tr("admin-staged-conflict-text"),
        ),
        Err(SaveError::Invalid(e)) => a.message(
            &s,
            StatusCode::CONFLICT,
            &tr("admin-unpublish-refused"),
            &e.to_string(),
        ),
        Err(SaveError::NotFound { .. }) => a.not_found(&s),
        Err(e) => a.error(&s, e),
    }
}

/// `POST /admin/content/<type>/<id>/staged/`: save the staged draft, or
/// (`_action` = `publish`, `discard`) publish it as last saved over the
/// live version or drop it.
pub(crate) async fn staged_save(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    match form.get("_action") {
        Some("publish") => end_staged(a, headers, uri, ty, id, form, true).await,
        Some("discard") => end_staged(a, headers, uri, ty, id, form, false).await,
        _ => save_to(a, headers, uri, ty, id, form, true).await,
    }
}

async fn end_staged(
    a: Admin,
    headers: HeaderMap,
    uri: Uri,
    ty: String,
    id: i64,
    form: FormData,
    publish: bool,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let (needs, verb) = if publish {
        (Action::Publish, "publish")
    } else {
        (Action::Edit, "edit")
    };
    if !s.access.can(&t.name, needs) {
        return a.forbidden(&s, &format!("{verb} {} items", t.name));
    }
    let tr = |id: &str| engine_core::i18n::t(id, &[]);
    let Some(version) = form.get("_version").and_then(|v| v.parse::<i32>().ok()) else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            &tr("admin-wf-form-incomplete"),
            &tr("admin-wf-reload-and-retry"),
        );
    };
    if publish && let Some(r) = a.publish_recheck(&s, uri.path()).await {
        return r;
    }
    let actor = Admin::actor(&s, &headers);
    let done = if publish {
        a.store()
            .publish_staged(&t.name, id, version, &actor)
            .await
            .map(|_| ())
    } else {
        a.store().discard_staged(&t.name, id, version, &actor).await
    };
    match done {
        Ok(()) => {
            // A review of it has nothing left to decide.
            #[cfg(feature = "workflow")]
            if let Err(e) = crate::workflow::end_review(&a, &t.name, id).await {
                return a.error(&s, e);
            }
            a.flash_to(
                &edit_url(&ty, id),
                engine_core::flash::Flash::success(tr(if publish {
                    "admin-staged-published"
                } else {
                    "admin-staged-discarded"
                })),
            )
        }
        Err(SaveError::Conflict { .. }) => a.message(
            &s,
            StatusCode::CONFLICT,
            &tr("admin-staged-conflict"),
            &tr("admin-staged-conflict-text"),
        ),
        Err(SaveError::Invalid(e)) => a.message(
            &s,
            StatusCode::CONFLICT,
            &tr("admin-staged-refused"),
            &e.to_string(),
        ),
        Err(SaveError::NotFound { .. }) => a.not_found(&s),
        Err(e) => a.error(&s, e),
    }
}

/// Save a form ([`engine_content::Store::save`]): over a published item it
/// stages a draft, unless `_action` = `save_publish` publishes it in the
/// same step. With `on_staged` it may be the draft left over an item
/// unpublished since, which stays apart from the item's own.
async fn save_to(
    a: Admin,
    headers: HeaderMap,
    uri: Uri,
    ty: String,
    id: i64,
    form: FormData,
    on_staged: bool,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // The item's own object grants (roles) join the roles' rights.
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.can(&t.name, Action::Edit) {
        return a.forbidden(&s, &format!("edit {} items", t.name));
    }
    let w = match load_working(&a, &s, &t, id).await {
        Ok(w) => w,
        Err(r) => return *r,
    };
    let live = w.live.status == Status::Published;
    let leftover = on_staged && !live && w.staged.is_some();
    let publish = form.get("_action") == Some("save_publish");
    if publish && !s.access.can(&t.name, Action::Publish) {
        return a.forbidden(&s, &format!("publish {} items", t.name));
    }
    let editing = if leftover || w.is_staged() {
        Editing::Staged(&w)
    } else {
        Editing::Row(&w)
    };
    let current = editing.item().unwrap_or(&w.live);
    let reg = a.store().registry();
    let cur_values = current_values(&t, current);
    let mut p = match forms::parse(reg, &t, &s.access, Action::Edit, &form, Some(&cur_values)) {
        Ok(p) => p,
        Err(r) => return refused(&a, &s, r),
    };
    if let Some(st) = form.get("_status") {
        p.values.insert("_status".into(), Json::String(st.into()));
    }
    if let Some(sl) = form.get("_slug") {
        p.values.insert("_slug".into(), Json::String(sl.into()));
    }
    let Some(version) = p.version else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            "Form incomplete",
            "This form did not say which version it edited, so it was not saved. Reload the page and try again.",
        );
    };
    // "Up to date with the source": the source's version this translation
    // now matches (DECISIONS.md, "Internationalisation").
    if t.translatable
        && let Some(v) = form.get("_up_to_date").and_then(|v| v.parse::<i32>().ok())
    {
        p.changes.source_version = Some(v);
    }
    // A slug the user did not change is not a change.
    if p.changes.slug.as_deref() == Some(current.slug.as_str()) {
        p.changes.slug = None;
    }
    // What the item is already is not a request to publish or unpublish it.
    if leftover || p.changes.status == Some(w.live.status) {
        p.changes.status = None;
    }
    if publish && !leftover {
        p.changes.status = Some(Status::Published);
    }
    // The editor says they have checked the draft against the newer live
    // version.
    p.changes.rebase = form.get("_rebase").and_then(|v| v.parse::<i32>().ok());
    if p.changes.status == Some(Status::Published)
        && let Some(r) = a.publish_recheck(&s, uri.path()).await
    {
        return r;
    }
    if p.action.is_some() {
        forms::apply_block_action(reg, &t, &s.access, Action::Edit, &mut p, &form);
        return form_page(
            &a,
            &s,
            &t,
            editing,
            &p.values,
            Some(version),
            &p.errors,
            StatusCode::OK,
            context! {},
        )
        .await;
    }
    if !p.errors.is_empty() {
        return form_page(
            &a,
            &s,
            &t,
            editing,
            &p.values,
            Some(version),
            &p.errors,
            StatusCode::UNPROCESSABLE_ENTITY,
            context! {},
        )
        .await;
    }
    let actor = Admin::actor(&s, &headers);
    let saved = if leftover {
        let base = form.get("_base").and_then(|v| v.parse::<i32>().ok());
        let base = p.changes.rebase.or(base).unwrap_or(0);
        a.store()
            .stage(&t.name, id, base, Some(version), &p.changes, &actor)
            .await
            .map(Saved::Staged)
    } else {
        a.store()
            .save(&t.name, id, version, &p.changes, &actor)
            .await
    };
    // A review with steps starts again: its approvals were of the text
    // before this save.
    #[cfg(feature = "workflow")]
    if saved.is_ok()
        && let Err(e) = crate::workflow::edited(&a, &t.name, id).await
    {
        return a.error(&s, e);
    }
    let tr = |id: &str| engine_core::i18n::t(id, &[]);
    match saved {
        Ok(Saved::Staged(_)) => a.flash_to(
            &if leftover {
                staged_url(&ty, id)
            } else {
                edit_url(&ty, id)
            },
            engine_core::flash::Flash::success(tr("admin-staged-saved")),
        ),
        Ok(Saved::Row(_)) if live => {
            let said = match p.changes.status {
                Some(Status::Published) => {
                    // A review of the draft has nothing left to decide.
                    #[cfg(feature = "workflow")]
                    if let Err(e) = crate::workflow::end_review(&a, &t.name, id).await {
                        return a.error(&s, e);
                    }
                    "admin-staged-published"
                }
                Some(Status::Draft) => "admin-unpublished-done",
                None => "admin-staged-unchanged",
            };
            a.flash_to(
                &edit_url(&ty, id),
                engine_core::flash::Flash::success(tr(said)),
            )
        }
        Ok(Saved::Row(_)) => a.flash_to(
            &edit_url(&ty, id),
            engine_core::flash::Flash::success(
                "Saved. The published pages are rewritten in a moment.",
            ),
        ),
        Err(SaveError::Conflict { expected, .. }) => {
            conflict(&a, &s, &t, id, expected, &p, leftover).await
        }
        Err(SaveError::Invalid(e)) => {
            form_page(
                &a,
                &s,
                &t,
                editing,
                &p.values,
                Some(version),
                &validation_errors(&e),
                StatusCode::UNPROCESSABLE_ENTITY,
                context! {},
            )
            .await
        }
        Err(SaveError::NotFound { .. }) => a.message(
            &s,
            StatusCode::CONFLICT,
            "Deleted meanwhile",
            "Someone deleted this item while you were editing it, so your changes could not be saved.",
        ),
        Err(e) => a.error(&s, e),
    }
}

/// The conflict screen: nothing was saved; show what differs between the
/// editor's version and the current one, and the form again with the
/// editor's values and the *current* version, so "save" now knowingly
/// replaces it. The current version is the draft staged over a published
/// item, if there is one (also with `leftover`, over an unpublished one).
async fn conflict(
    a: &Admin,
    s: &Session,
    t: &TypeDef,
    id: i64,
    expected: i32,
    p: &Parsed,
    leftover: bool,
) -> Response {
    let w = match load_working(a, s, t, id).await {
        Ok(w) => w,
        Err(r) => return *r,
    };
    let staged = w.staged.as_ref().filter(|_| leftover || w.is_staged());
    let editing = if staged.is_some() {
        Editing::Staged(&w)
    } else {
        Editing::Row(&w)
    };
    let current = editing.item().unwrap_or(&w.live);
    let now = current.version;
    let revisions = a.store().revisions(&t.name, id).await.unwrap_or_default();
    // Only the live page keeps its versions; a staged draft has one.
    let base: Option<Values> = revisions
        .iter()
        .find(|r| staged.is_none() && r.version == expected)
        .and_then(|r| serde_json::from_value::<Item>(r.data.clone()).ok())
        .map(|i| forms::item_values(t, &i));
    let latest = revisions.iter().find(|r| r.version == current.version);
    let theirs = forms::item_values(t, current);
    let mut rows = Vec::new();
    for f in &t.fields {
        if s.access.field(&t.name, &f.name, Action::View) == FieldAccess::None {
            continue;
        }
        let Some(mine) = p.values.get(&f.name) else {
            continue;
        };
        if !p.changes.fields.iter().any(|(n, _)| n == &f.name) {
            continue;
        }
        let (y, th) = (
            forms::display(f.kind, mine),
            forms::display(f.kind, theirs.get(&f.name).unwrap_or(&Json::Null)),
        );
        if y.trim() == th.trim() {
            continue;
        }
        let b = base
            .as_ref()
            .map(|b| forms::display(f.kind, b.get(&f.name).unwrap_or(&Json::Null)));
        rows.push(ConflictRow {
            label: forms::label_of(f),
            both: b
                .as_ref()
                .is_some_and(|b| b.trim() != th.trim() && b.trim() != y.trim()),
            yours: y,
            theirs: th,
        });
    }
    let ctx = context! {
        conflict => context! {
            expected => shown_version(expected), current => shown_version(now), rows,
            by => staged.map_or_else(|| latest.and_then(|r| r.author.clone()), |d| d.author.clone()),
            at => staged.map_or_else(|| latest.map(|r| r.created_at.clone()), |d| Some(d.updated_at.clone())),
            status_changed => current.status.as_str() != p.values.get("_status").and_then(Json::as_str).unwrap_or(current.status.as_str()),
        },
    };
    form_page(
        a,
        s,
        t,
        editing,
        &p.values,
        Some(now),
        &p.errors,
        StatusCode::CONFLICT,
        ctx,
    )
    .await
}

pub(crate) async fn delete_form(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // The item's own object grants (roles) join the roles' rights.
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.can(&t.name, Action::Delete) {
        return a.forbidden(&s, &format!("delete {} items", t.name));
    }
    let w = match load_working(&a, &s, &t, id).await {
        Ok(w) => w,
        Err(r) => return *r,
    };
    let item = &w.live;
    a.page(
        StatusCode::OK,
        "admin/delete.html",
        a.base(&s, &format!("Delete {}", title_of(&t, item))),
        context! {
            ty => context! { name => t.name, label => t.label },
            item => context! { id => item.id, title => title_of(&t, item), version => item.version,
                               status => item.status.as_str(), url => a.site().item_path(item) },
            // Deleted with it: the page says so.
            staged => w.staged.is_some(), version => w.draft().version,
        },
    )
}

pub(crate) async fn delete(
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
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // The item's own object grants (roles) join the roles' rights.
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.can(&t.name, Action::Delete) {
        return a.forbidden(&s, &format!("delete {} items", t.name));
    }
    let Some(version) = form.get("_version").and_then(|v| v.parse::<i32>().ok()) else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            "Form incomplete",
            "The form did not say which version to delete.",
        );
    };
    match a
        .store()
        .delete(&t.name, id, Some(version), &Admin::actor(&s, &headers))
        .await
    {
        Ok(()) | Err(SaveError::NotFound { .. }) => {
            crate::contrib::forget_grants(&a, &t.name, id).await;
            a.flash_to(
                &format!("/admin/content/{ty}/"),
                engine_core::flash::Flash::success("Deleted."),
            )
        }
        Err(SaveError::Held(_)) => a.message(
            &s,
            StatusCode::CONFLICT,
            &engine_core::i18n::t("admin-holds-not-deleted", &[]),
            &engine_core::i18n::t("admin-holds-item-kept", &[]),
        ),
        Err(SaveError::Conflict { current, .. }) => a.page(
            StatusCode::CONFLICT,
            "admin/message.html",
            a.base(&s, "Not deleted"),
            context! {
                message => format!("Someone saved this item (now version {}) after you opened the delete page, so it was not deleted. Look at the current version first.", shown_version(current)),
                link => context! { url => edit_url(&ty, id), label => "Open the current version" },
            },
        ),
        Err(e) => a.error(&s, e),
    }
}

/// Fields of a stored item the user may see, for read-only display.
pub(crate) fn readable_fields(t: &TypeDef, access: &Access, item: &Item) -> Vec<Value> {
    let values = forms::item_values(t, item);
    t.fields
        .iter()
        .filter(|f| access.field(&t.name, &f.name, Action::View) != FieldAccess::None)
        .map(|f| {
            context! {
                label => forms::label_of(f),
                kind => f.kind.as_str(),
                value => forms::display(f.kind, values.get(&f.name).unwrap_or(&Json::Null)),
            }
        })
        .collect()
}

pub(crate) async fn revisions(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id)): Path<(String, i64)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // The item's own object grants (roles) join the roles' rights.
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let revs = match a.store().revisions(&t.name, id).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    if revs.is_empty() {
        return a.not_found(&s);
    }
    let item = a
        .store()
        .get(&t.name, &Key::Id(id), None)
        .await
        .ok()
        .flatten();
    let title = item
        .as_ref()
        .map(|i| title_of(&t, i))
        .unwrap_or_else(|| format!("{} #{id}", t.label));
    let rows: Vec<Value> = revs
        .iter()
        .map(|r| {
            context! {
                version => r.version, op => r.op, author => r.author, created_at => r.created_at,
                current => item.as_ref().is_some_and(|i| i.version == r.version),
                href => format!("/admin/content/{ty}/{id}/revisions/{}/", r.version),
            }
        })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/revisions.html",
        a.base(&s, &format!("History: {title}")),
        context! {
            ty => context! { name => t.name, label => t.label },
            id, item_title => title, exists => item.is_some(), rows,
        },
    )
}

pub(crate) async fn revision(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id, version)): Path<(String, i64, i32)>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // The item's own object grants (roles) join the roles' rights.
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let rev = match a.store().revision(&t.name, id, version).await {
        Ok(Some(r)) => r,
        Ok(None) => return a.not_found(&s),
        Err(e) => return a.error(&s, e),
    };
    let Ok(old) = serde_json::from_value::<Item>(rev.data.clone()) else {
        return a.error(
            &s,
            anyhow::anyhow!("revision data does not match the item format"),
        );
    };
    let w = a
        .store()
        .working(&t.name, &Key::Id(id))
        .await
        .ok()
        .flatten();
    a.page(
        StatusCode::OK,
        "admin/revision.html",
        a.base(&s, &format!("{} version {version}", title_of(&t, &old))),
        context! {
            ty => context! { name => t.name, label => t.label },
            id, version, op => rev.op, author => rev.author, created_at => rev.created_at,
            slug => old.slug, status => old.status.as_str(),
            fields => readable_fields(&t, &s.access, &old),
            // The version the restore replaces: the staged draft's, if any.
            current_version => w.as_ref().map(|w| w.draft().version),
            shown => w.as_ref().map(|w| shown_version(w.draft().version)),
            live => w.as_ref().is_some_and(|w| w.live.status == Status::Published),
            staged => w.as_ref().is_some_and(Working::is_staged),
            can_restore => w.as_ref().is_some_and(|w| w.draft().version != version)
                && s.access.can(&t.name, Action::Edit) && rev.op != "delete",
        },
    )
}

pub(crate) async fn restore(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((ty, id, version)): Path<(String, i64, i32)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let t = match viewable(&a, &s, &ty) {
        Ok(t) => t.clone(),
        Err(r) => return *r,
    };
    // The item's own object grants (roles) join the roles' rights.
    let s = match narrowed(&a, s, &t, id).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !s.access.can(&t.name, Action::Edit) {
        return a.forbidden(&s, &format!("edit {} items", t.name));
    }
    let Some(expected) = form.get("_version").and_then(|v| v.parse::<i32>().ok()) else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            "Form incomplete",
            "The form did not say which version it replaces.",
        );
    };
    // Only fields the user may write come back; the rest stay as they are.
    let access = &s.access;
    match a
        .store()
        .restore(
            &t.name,
            id,
            version,
            expected,
            |name| access.field(&t.name, name, Action::Edit) == FieldAccess::Write,
            access.limit(&t.name).cloned(),
            &Admin::actor(&s, &headers),
        )
        .await
    {
        Ok(saved) => a.flash_to(
            &edit_url(&ty, id),
            engine_core::flash::Flash::success(if saved.is_staged() {
                engine_core::i18n::t("admin-staged-restored", &[])
            } else {
                "Restored. This is now the current version.".into()
            }),
        ),
        Err(SaveError::Conflict { current, .. }) => a.page(
            StatusCode::CONFLICT,
            "admin/message.html",
            a.base(&s, "Not restored"),
            context! {
                message => format!("Someone saved this item (now version {}) after you opened this page, so version {version} was not restored. Look at the current version first.", shown_version(current)),
                link => context! { url => format!("/admin/content/{ty}/{id}/revisions/{version}/"), label => "Back to this version" },
            },
        ),
        Err(SaveError::Invalid(e)) => a.message(
            &s,
            StatusCode::UNPROCESSABLE_ENTITY,
            "Not restored",
            &format!("Version {version} is no longer valid for this type: {e}"),
        ),
        Err(SaveError::NotFound { .. }) => a.not_found(&s),
        Err(e) => a.error(&s, e),
    }
}

// ----- taxonomy --------------------------------------------------------------

fn taxonomy_allowed(a: &Admin, s: &Session) -> Result<(), Refusal> {
    if s.access.can_manage_taxonomy() {
        Ok(())
    } else {
        Err(Box::new(a.forbidden(s, "manage taxonomy terms")))
    }
}

pub(crate) async fn vocabularies(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = taxonomy_allowed(&a, &s) {
        return *r;
    }
    let mut vocabs = Vec::new();
    for v in a.store().registry().vocabularies() {
        let n = a.store().terms(v).await.map(|t| t.len()).unwrap_or(0);
        vocabs.push(context! { name => v, count => n });
    }
    a.page(
        StatusCode::OK,
        "admin/vocabularies.html",
        a.base(&s, "Taxonomy"),
        context! { vocabs },
    )
}

pub(crate) async fn terms(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(vocab): Path<String>,
    Query(q): Query<NoticeQ>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = taxonomy_allowed(&a, &s) {
        return *r;
    }
    if !a.store().registry().is_vocabulary(&vocab) {
        return a.not_found(&s);
    }
    let terms = match a.store().terms(&vocab).await {
        Ok(t) => t,
        Err(e) => return a.error(&s, e),
    };
    let rows: Vec<Value> = terms
        .iter()
        .map(|t| context! { id => t.id, name => t.name, slug => t.slug, version => t.version, url => a.site().term_path(t) })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/terms.html",
        a.base(&s, &format!("Taxonomy: {vocab}")),
        context! { vocab, rows, notice => q.notice },
    )
}

fn term_result(
    a: &Admin,
    s: &Session,
    vocab: &str,
    r: Result<(), SaveError>,
    done: &str,
) -> Response {
    match r {
        Ok(()) => see_other(&format!("/admin/taxonomy/{vocab}/?notice={done}")),
        Err(SaveError::Conflict { .. }) => a.page(
            StatusCode::CONFLICT,
            "admin/message.html",
            a.base(s, "Not saved"),
            context! {
                message => "Someone changed this term after you opened the page, so your change was not saved.",
                link => context! { url => format!("/admin/taxonomy/{vocab}/"), label => "See the current terms" },
            },
        ),
        Err(SaveError::NotFound { .. }) => a.not_found(s),
        Err(SaveError::Invalid(e)) => a.message(s, StatusCode::UNPROCESSABLE_ENTITY, "Not saved", &e.to_string()),
        Err(e) => a.error(s, e),
    }
}

pub(crate) async fn rename_term(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((vocab, id)): Path<(String, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = taxonomy_allowed(&a, &s) {
        return *r;
    }
    let version = form
        .get("_version")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let r = a
        .store()
        .rename_term(&vocab, id, version, form.get("name").unwrap_or(""))
        .await
        .map(|_| ());
    term_result(&a, &s, &vocab, r, "renamed")
}

pub(crate) async fn delete_term(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path((vocab, id)): Path<(String, i64)>,
    Form(form): Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = taxonomy_allowed(&a, &s) {
        return *r;
    }
    let version = form
        .get("_version")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let r = a.store().delete_term(&vocab, id, version).await;
    term_result(&a, &s, &vocab, r, "deleted")
}
