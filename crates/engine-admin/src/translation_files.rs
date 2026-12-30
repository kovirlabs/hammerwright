//! XLIFF 2.0 export and import for translation vendors (spec v1.2,
//! translation workflow; DECISIONS.md, "XLIFF for translation vendors").
//!
//! * `GET /admin/translations/export/`: a target language and a selection
//!   (out-of-date and missing items, every item, or a content release's
//!   items; one type or all) as one XLIFF file, or a zip of one file per
//!   type. One statement per type (`Store::translation_pairs`).
//! * `GET|POST /admin/translations/import/`: upload a file (or a zip of
//!   them); it is checked whole ([`engine_content::xliff::parse`], then
//!   every unit against the site: unknown types, items or fields refuse
//!   the file) and a preview lists what would change, with the units whose
//!   source changed since the export flagged. The checked file waits in
//!   `engine_translation_imports` for the same account.
//! * `POST /admin/translations/import/apply/`: the preview's file, checked
//!   again against the site as it is now, written in one `Batch`: all of
//!   it or nothing. A missing translation is made (as a draft); an
//!   existing one gets the new text as the editor's save does: a draft in
//!   place, a published one as a draft staged over it (D053, D054). Stale units are left out unless asked for, and an item is
//!   marked up to date only when every unit of it in the file matches the
//!   source's current version. One audit row per import, and each item's
//!   own rows share its batch id.
//!
//! Content roles only (D039): role rights on the type (view to export;
//! edit, or create for a missing translation, and write on each field to
//! import). Imported drafts are published through the type's workflow as
//! usual (D052).

use std::collections::BTreeMap;

use axum::extract::{Multipart, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use engine_auth::web::FormData;
use engine_auth::{Action, FieldAccess, Session};
use engine_content::lifecycle::{Action as LAction, Event};
use engine_content::store::{TranslationPair, TranslationState};
use engine_content::types::{FieldKind, TypeDef};
use engine_content::xliff::{self, ExportItem, ExportUnit, Limits, Unit};
use engine_core::i18n::fluent::Arg;
use minijinja::{Value, context};
use serde_json::Value as Json;

use crate::Admin;

/// The fields a vendor translates: text and Markdown, never `sensitive` ones.
fn text_fields(t: &TypeDef) -> impl Iterator<Item = &engine_content::types::FieldDef> {
    t.fields
        .iter()
        .filter(|f| matches!(f.kind, FieldKind::Text | FieldKind::Markdown) && !f.sensitive)
}

fn text_of<'j>(row: &'j Json, field: &str) -> Option<&'j str> {
    row.get(field).and_then(Json::as_str)
}

fn label_of(t: &TypeDef, p: &TranslationPair) -> String {
    t.title_field
        .as_deref()
        .and_then(|f| text_of(&p.source, f))
        .filter(|x| !x.trim().is_empty())
        .or_else(|| text_of(&p.source, "slug"))
        .unwrap_or("")
        .to_string()
}

/// The site's languages other than the default, with names.
fn target_langs(a: &Admin) -> Vec<(String, String)> {
    let locales = a.store().registry().locales();
    let default = locales.default().tag.to_string();
    locales
        .list()
        .iter()
        .filter(|l| *l.tag != *default)
        .map(|l| (l.tag.to_string(), l.name.clone()))
        .collect()
}

fn refused(a: &Admin, s: &Session) -> Response {
    a.forbidden(s, &engine_core::i18n::t("admin-tr-forbidden", &[]))
}

/// `GET /admin/translations/export/?lang=&type=&select=needs|all|release&release=&format=xlf|zip`
pub(crate) async fn export(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<Vec<(String, String)>>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let arg = |k: &str| {
        q.iter()
            .find(|(n, v)| n == k && !v.is_empty())
            .map(|(_, v)| v.as_str())
    };
    let reg = a.store().registry();
    let types: Vec<TypeDef> = reg
        .types()
        .filter(|t| t.translatable && s.access.role_can(&t.name, Action::View))
        .filter(|t| arg("type").is_none_or(|n| n == t.name))
        .cloned()
        .collect();
    let langs = target_langs(&a);
    if types.is_empty() || langs.is_empty() {
        return refused(&a, &s);
    }
    let Some(lang) = arg("lang").filter(|l| langs.iter().any(|(t, _)| t == l)) else {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            "admin-xl-export",
            &engine_core::i18n::t("admin-xl-pick-language", &[]),
        );
    };
    let select = arg("select").unwrap_or("needs");
    let states: &[TranslationState] = match select {
        "all" => &[],
        _ => &[TranslationState::Missing, TranslationState::OutOfDate],
    };
    // A release's items, by type (`workflow` only).
    let members: Option<Vec<(String, i64)>> = if select == "release" {
        let Some(id) = arg("release").and_then(|r| r.parse::<i64>().ok()) else {
            return a.not_found(&s);
        };
        match release_members(&a, id).await {
            Ok(m) => Some(m),
            Err(e) => return a.error(&s, e),
        }
    } else {
        None
    };
    let limits = Limits::for_machine();
    let mut files: Vec<(String, Vec<ExportItem>)> = Vec::new();
    let mut units = 0usize;
    for t in &types {
        let ids: Option<Vec<i64>> = members.as_ref().map(|m| {
            m.iter()
                .filter(|(ty, _)| *ty == t.name)
                .map(|(_, id)| *id)
                .collect()
        });
        let pairs = match a
            .store()
            .translation_pairs(
                &t.name,
                lang,
                if members.is_some() { &[] } else { states },
                ids.as_deref(),
                s.access.limit(&t.name),
                limits.max_units as i64 + 1,
            )
            .await
        {
            Ok(p) => p,
            Err(e) => return a.error(&s, e),
        };
        // A translation's text is its staged draft's, which may be outside a
        // role's limits though the live version is not.
        let rights = match pair_rights(&a, &s, &t.name, &pairs).await {
            Ok(r) => r,
            Err(e) => return a.error(&s, e),
        };
        let mut items = Vec::with_capacity(pairs.len());
        for p in &pairs {
            let ids = [Some(p.id), p.translation.map(|(id, _)| id)];
            if !ids.iter().flatten().all(|id| rights.can(*id, Action::View)) {
                continue;
            }
            let us: Vec<ExportUnit> = text_fields(t)
                // As the edit form: not the fields hidden from this role.
                .filter(|f| s.access.field(&t.name, &f.name, Action::Edit) != FieldAccess::None)
                .filter_map(|f| {
                    let src = text_of(&p.source, &f.name).filter(|x| !x.is_empty())?;
                    Some(ExportUnit {
                        field: f.name.clone(),
                        markdown: f.kind == FieldKind::Markdown,
                        source: src.to_string(),
                        target: p
                            .target
                            .as_ref()
                            .and_then(|r| text_of(r, &f.name))
                            .map(str::to_string),
                    })
                })
                .collect();
            units += us.len();
            if !us.is_empty() {
                items.push(ExportItem {
                    item_type: t.name.clone(),
                    id: p.id,
                    version: p.version,
                    label: label_of(t, p),
                    units: us,
                });
            }
        }
        if units > limits.max_units {
            return a.message(
                &s,
                StatusCode::UNPROCESSABLE_ENTITY,
                "admin-xl-export",
                &engine_core::i18n::t(
                    "admin-xl-too-many",
                    &[("n", Arg::Num(limits.max_units as f64))],
                ),
            );
        }
        if !items.is_empty() {
            files.push((t.name.clone(), items));
        }
    }
    if files.is_empty() {
        return a.message(
            &s,
            StatusCode::OK,
            "admin-xl-export",
            &engine_core::i18n::t("admin-xl-nothing", &[]),
        );
    }
    let src = reg.default_locale();
    let stamp = engine_db::Timestamp::now().iso();
    let day = stamp.get(..10).unwrap_or("export");
    let (body, ctype, name) = if arg("format") == Some("zip") {
        let entries: Vec<(String, Vec<u8>)> = files
            .iter()
            .map(|(ty, items)| {
                (
                    format!("{ty}-{lang}.xlf"),
                    xliff::write(&src, lang, items).into_bytes(),
                )
            })
            .collect();
        (
            xliff::zip(&entries),
            "application/zip",
            format!("translations-{lang}-{day}.zip"),
        )
    } else {
        let all: Vec<ExportItem> = files.into_iter().flat_map(|(_, i)| i).collect();
        (
            xliff::write(&src, lang, &all).into_bytes(),
            "application/xliff+xml",
            format!("translations-{lang}-{day}.xlf"),
        )
    };
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

#[cfg(feature = "workflow")]
async fn release_members(a: &Admin, id: i64) -> anyhow::Result<Vec<(String, i64)>> {
    let rows = engine_db::query(
        "SELECT item_type, item_id FROM engine_release_items WHERE release_id = $1",
    )
    .bind(id)
    .rows(a.store().db())
    .await?;
    rows.iter()
        .map(|r| Ok((r.get("item_type")?, r.get("item_id")?)))
        .collect()
}

#[cfg(not(feature = "workflow"))]
async fn release_members(_: &Admin, _: i64) -> anyhow::Result<Vec<(String, i64)>> {
    Ok(Vec::new())
}

/// The releases offered on the export form (`workflow` only).
#[cfg(feature = "workflow")]
pub(crate) async fn releases(a: &Admin) -> Vec<Value> {
    let rows = engine_db::query(
        "SELECT id, name FROM engine_releases WHERE state IN ('draft', 'scheduled', 'failed') \
         ORDER BY id DESC LIMIT 50",
    )
    .rows(a.store().db())
    .await
    .unwrap_or_default();
    rows.iter()
        .filter_map(|r| {
            let id: i64 = r.get("id").ok()?;
            let name: String = r.get("name").ok()?;
            Some(context! { id, name })
        })
        .collect()
}

#[cfg(not(feature = "workflow"))]
pub(crate) async fn releases(_: &Admin) -> Vec<Value> {
    Vec::new()
}

// ---- import ---------------------------------------------------------------

/// The account's rights on both sides of `pairs`, read together.
async fn pair_rights(
    a: &Admin,
    s: &Session,
    ty: &str,
    pairs: &[TranslationPair],
) -> anyhow::Result<crate::contrib::Rights> {
    let ids: Vec<i64> = pairs
        .iter()
        .flat_map(|p| [Some(p.id), p.translation.map(|(id, _)| id)])
        .flatten()
        .collect();
    crate::contrib::rights_on(a, &s.access, ty, &ids).await
}

/// One item's changes in an import.
struct Change {
    ty: String,
    id: i64,
    label: String,
    /// The translation (id, version), or none: it is made.
    translation: Option<(i64, i32)>,
    source_version: i32,
    /// (field, current text, new text, stale)
    fields: Vec<(String, Option<String>, String, bool)>,
    /// Units of this item in the file whose source changed since export.
    stale: usize,
    /// Units of this item in the file without a target.
    untranslated: usize,
}

/// A checked import: what it would change.
struct Plan {
    lang: String,
    changes: Vec<Change>,
    units: usize,
}

/// Parse an upload (an XLIFF file or a zip of them) into units.
fn read(bytes: &[u8], limits: &Limits) -> Result<(String, String, Vec<Unit>), String> {
    let docs = if xliff::is_zip(bytes) {
        let mut out = Vec::new();
        for (name, b) in xliff::unzip(bytes, limits)? {
            out.push(xliff::parse(&b, limits).map_err(|e| format!("{name}: {e}"))?);
        }
        out
    } else {
        vec![xliff::parse(bytes, limits)?]
    };
    let (src, trg) = (docs[0].src_lang.clone(), docs[0].trg_lang.clone());
    let mut units = Vec::new();
    for d in docs {
        if d.trg_lang != trg {
            return Err(
                "the files are for different languages; import one language at a time".into(),
            );
        }
        units.extend(d.units);
        if units.len() > limits.max_units {
            return Err(format!(
                "the files have more than {} units, the most this server takes per import",
                limits.max_units
            ));
        }
    }
    Ok((src, trg, units))
}

/// Check units against the site and the account's rights; refuse the whole
/// import on anything unknown.
async fn plan(
    a: &Admin,
    s: &Session,
    src: &str,
    lang: &str,
    units: Vec<Unit>,
) -> Result<Plan, String> {
    let reg = a.store().registry();
    let default = reg.default_locale();
    if !src.is_empty() && src != default {
        return Err(format!(
            "the file translates from `{src}`, but this site's items are written in `{default}`"
        ));
    }
    if !target_langs(a).iter().any(|(t, _)| t == lang) {
        return Err(format!(
            "`{lang}` is not one of this site's other languages"
        ));
    }
    let n = units.len();
    // type → item → units
    let mut by: BTreeMap<String, BTreeMap<i64, Vec<Unit>>> = BTreeMap::new();
    for u in units {
        by.entry(u.item_type.clone())
            .or_default()
            .entry(u.item)
            .or_default()
            .push(u);
    }
    let mut changes = Vec::new();
    for (ty, items) in by {
        let Some(t) = reg.get(&ty).filter(|t| t.translatable) else {
            return Err(format!("`{ty}` is not a translatable type of this site"));
        };
        if !s.access.role_can(&t.name, Action::View) {
            return Err(format!(
                "your roles do not allow you to work on {}",
                t.label
            ));
        }
        let ids: Vec<i64> = items.keys().copied().collect();
        let pairs = a
            .store()
            .translation_pairs(&ty, lang, &[], Some(&ids), None, ids.len() as i64 * 2)
            .await
            .map_err(|e| format!("the site could not be read: {e:#}"))?;
        let rights = pair_rights(a, s, &ty, &pairs)
            .await
            .map_err(|e| format!("the site could not be read: {e:#}"))?;
        let fresh = s.access.for_new(&ty);
        for (id, us) in items {
            let Some(p) = pairs.iter().find(|p| p.id == id) else {
                return Err(format!(
                    "{ty} #{id} is not one of this site's {default} items; export again"
                ));
            };
            // Changing a translation needs the right to edit it; making one
            // copies its source, which must be one the account may see.
            let sees = rights.can(id, Action::View);
            let (right, acc, ok) = match p.translation {
                Some((tr, _)) => {
                    let acc = rights.on(tr);
                    let ok = acc.can(&ty, Action::Edit);
                    (Action::Edit, acc, ok)
                }
                None => {
                    let ok = sees && fresh.can(&ty, Action::Create);
                    (Action::Create, fresh.clone(), ok)
                }
            };
            if !ok {
                // Named only to an account that may see it.
                return Err(match sees {
                    true => format!(
                        "your roles do not allow you to translate “{}” ({ty} #{id})",
                        label_of(t, p)
                    ),
                    false => format!(
                        "your roles do not allow you to translate some of the {} in the file",
                        t.label
                    ),
                });
            }
            let mut c = Change {
                ty: ty.clone(),
                id,
                label: if sees { label_of(t, p) } else { String::new() },
                translation: p.translation,
                source_version: p.version,
                fields: Vec::new(),
                stale: 0,
                untranslated: 0,
            };
            for u in us {
                if !text_fields(t).any(|f| f.name == u.field) {
                    return Err(format!(
                        "{ty} #{id}: `{}` is not a translatable field of {}",
                        u.field, t.label
                    ));
                }
                if acc.field(&ty, &u.field, right) != FieldAccess::Write {
                    return Err(format!(
                        "your roles do not allow you to change `{}` of {}",
                        u.field, t.label
                    ));
                }
                let stale = u.version != p.version;
                c.stale += usize::from(stale);
                let Some(new) = u.target.filter(|x| !x.trim().is_empty()) else {
                    c.untranslated += 1;
                    continue;
                };
                let current = p
                    .target
                    .as_ref()
                    .and_then(|r| text_of(r, &u.field))
                    .map(str::to_string);
                if current.as_deref() != Some(new.as_str()) {
                    c.fields.push((u.field, current, new, stale));
                }
            }
            changes.push(c);
        }
    }
    Ok(Plan {
        lang: lang.to_string(),
        changes,
        units: n,
    })
}

impl Change {
    /// Marked up to date: every unit of the item in the file is
    /// translated and matches the source's current version.
    fn up_to_date(&self) -> bool {
        self.stale == 0 && self.untranslated == 0
    }
    /// The fields written, stale ones only when asked.
    fn writes(&self, with_stale: bool) -> Vec<(String, Json)> {
        self.fields
            .iter()
            .filter(|(_, _, _, st)| with_stale || !st)
            .map(|(f, _, new, _)| (f.clone(), Json::String(new.clone())))
            .collect()
    }
    /// Whether applying writes anything.
    fn acts(&self, with_stale: bool) -> bool {
        !self.writes(with_stale).is_empty() || (self.up_to_date() && self.translation.is_some())
    }
}

fn clip(s: &str) -> String {
    const MAX: usize = 280;
    if s.chars().count() <= MAX {
        return s.to_string();
    }
    let mut o: String = s.chars().take(MAX).collect();
    o.push('…');
    o
}

fn import_page(a: &Admin, s: &Session, status: StatusCode, ctx: Value) -> Response {
    a.page(
        status,
        "admin/translation_import.html",
        a.base(s, &engine_core::i18n::t("admin-xl-import", &[])),
        ctx,
    )
}

fn import_form_ctx(error: Option<String>) -> Value {
    let l = Limits::for_machine();
    context! { form => true, error, max_kib => l.max_bytes / 1024, max_units => l.max_units }
}

/// May the account import at all: a multilingual site and a translatable
/// type it may edit or create.
pub(crate) fn may_import(a: &Admin, s: &Session) -> bool {
    !target_langs(a).is_empty()
        && a.store().registry().types().any(|t| {
            t.translatable
                && (s.access.role_can(&t.name, Action::Edit)
                    || s.access.role_can(&t.name, Action::Create))
        })
}

/// `GET /admin/translations/import/`
pub(crate) async fn import_form(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !may_import(&a, &s) {
        return refused(&a, &s);
    }
    import_page(&a, &s, StatusCode::OK, import_form_ctx(None))
}

/// `POST /admin/translations/import/` (multipart: `_csrf`, `file`): check
/// and preview.
pub(crate) async fn import_preview(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    mp: Multipart,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let limits = Limits::for_machine();
    let (body, token) = read_file(mp, limits.max_bytes).await;
    let form = FormData(vec![("_csrf".into(), token)]);
    if !engine_auth::web::csrf_ok(&s, &headers, &form) {
        return engine_auth::web::forbidden_csrf(a.ui());
    }
    if !may_import(&a, &s) {
        return refused(&a, &s);
    }
    let bad = |e: String| {
        import_page(
            &a,
            &s,
            StatusCode::UNPROCESSABLE_ENTITY,
            import_form_ctx(Some(e)),
        )
    };
    let body = match body {
        Ok(b) => b,
        Err(e) => return bad(e),
    };
    let p = match read(&body, &limits) {
        Ok((src, lang, units)) => match plan(&a, &s, &src, &lang, units).await {
            Ok(p) => p,
            Err(e) => return bad(e),
        },
        Err(e) => return bad(e),
    };
    // Keep the checked file for the apply (this account's, for a day).
    let pending = engine_content::lifecycle::random_hex(16);
    let db = a.store().db();
    let kept = async {
        engine_db::query(
            "DELETE FROM engine_translation_imports \
             WHERE created_at < now() - interval '1 day' OR user_id = $1",
        )
        .bind(s.user.id)
        .execute(db)
        .await?;
        engine_db::query(
            "INSERT INTO engine_translation_imports (token, user_id, body) VALUES ($1, $2, $3)",
        )
        .bind(pending.as_str())
        .bind(s.user.id)
        .bind(body)
        .execute(db)
        .await
    }
    .await;
    if let Err(e) = kept {
        return a.error(&s, e);
    }
    let lang_name = target_langs(&a)
        .into_iter()
        .find(|(t, _)| *t == p.lang)
        .map_or_else(|| p.lang.clone(), |(_, n)| n);
    let stale: usize = p.changes.iter().map(|c| c.stale).sum();
    let items: Vec<Value> = p
        .changes
        .iter()
        .filter(|c| c.acts(true))
        .map(|c| {
            context! {
                label => if c.label.is_empty() { format!("{} #{}", c.ty, c.id) } else { c.label.clone() },
                ty => c.ty, id => c.id,
                creates => c.translation.is_none(),
                up_to_date => c.up_to_date(),
                stale => c.stale,
                fields => c.fields.iter().map(|(f, cur, new, st)| context! {
                    field => f, current => cur.as_deref().map(clip), new => clip(new), stale => st,
                }).collect::<Vec<_>>(),
            }
        })
        .collect();
    import_page(
        &a,
        &s,
        StatusCode::OK,
        context! {
            preview => true,
            token => pending,
            lang => p.lang, lang_name,
            dir => if engine_core::i18n::data::is_rtl(&p.lang) { "rtl" } else { "ltr" },
            units => p.units,
            n_items => items.len(),
            n_new => p.changes.iter().filter(|c| c.translation.is_none() && c.acts(true)).count(),
            stale,
            items,
        },
    )
}

/// The upload's `file` (at most `limit` bytes) and its `_csrf`.
async fn read_file(mp: Multipart, limit: usize) -> (Result<Vec<u8>, String>, String) {
    read_upload(mp, limit, "admin-xl-choose").await
}

/// A multipart upload's `file` (at most `limit` bytes) and its `_csrf`;
/// `empty` is the catalogue key said when no file was sent.
pub(crate) async fn read_upload(
    mut mp: Multipart,
    limit: usize,
    empty: &str,
) -> (Result<Vec<u8>, String>, String) {
    let mut csrf = String::new();
    let mut file = Vec::new();
    loop {
        let field = match mp.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return (Err(format!("the upload could not be read: {e}")), csrf),
        };
        match field.name().unwrap_or("") {
            "_csrf" => csrf = field.text().await.unwrap_or_default(),
            "file" => {
                let mut f = field;
                loop {
                    match f.chunk().await {
                        Ok(Some(c)) => {
                            if file.len() + c.len() > limit {
                                return (
                                    Err(format!(
                                        "the file is over {} KiB, the most this server takes per import",
                                        limit / 1024
                                    )),
                                    csrf,
                                );
                            }
                            file.extend_from_slice(&c);
                        }
                        Ok(None) => break,
                        Err(e) => return (Err(format!("the upload could not be read: {e}")), csrf),
                    }
                }
            }
            _ => {}
        }
    }
    if file.is_empty() {
        return (Err(engine_core::i18n::t(empty, &[])), csrf);
    }
    (Ok(file), csrf)
}

/// `POST /admin/translations/import/apply/` (`token`, `stale`): write it.
pub(crate) async fn import_apply(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    axum::Form(form): axum::Form<FormData>,
) -> Response {
    let s = match a.require_post(&headers, &uri, &form).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if !may_import(&a, &s) {
        return refused(&a, &s);
    }
    let token = form.get("token").unwrap_or_default().to_string();
    let with_stale = form.get("stale").is_some_and(|v| !v.is_empty());
    let bad = |e: String| {
        import_page(
            &a,
            &s,
            StatusCode::UNPROCESSABLE_ENTITY,
            import_form_ctx(Some(e)),
        )
    };
    let mut b = match a.store().batch().await {
        Ok(b) => b,
        Err(e) => return a.error(&s, anyhow::anyhow!("{e}")),
    };
    // Taken in the batch: kept if the import fails, gone once it is done.
    let body: Option<Vec<u8>> = match b.tx() {
        Ok(tx) => match engine_db::query(
            "DELETE FROM engine_translation_imports WHERE token = $1 AND user_id = $2 \
             AND created_at > now() - interval '1 day' RETURNING body",
        )
        .bind(token.as_str())
        .bind(s.user.id)
        .scalar_opt(&mut *tx)
        .await
        {
            Ok(b) => b,
            Err(e) => return a.error(&s, e),
        },
        Err(e) => return a.error(&s, e),
    };
    let Some(body) = body else {
        return bad(engine_core::i18n::t("admin-xl-gone", &[]));
    };
    let limits = Limits::for_machine();
    let p = match read(&body, &limits) {
        Ok((src, lang, units)) => match plan(&a, &s, &src, &lang, units).await {
            Ok(p) => p,
            Err(e) => return bad(e),
        },
        Err(e) => return bad(e),
    };
    let batch = engine_content::lifecycle::new_batch();
    let actor = Admin::actor(&s, &headers).with_batch(batch.clone());
    let (mut made, mut changed, mut staged) = (0usize, 0usize, 0usize);
    for c in &p.changes {
        if !c.acts(with_stale) {
            continue;
        }
        let ch = engine_content::store::Changes {
            fields: c.writes(with_stale),
            source_version: c
                .translation
                .and(c.up_to_date().then_some(c.source_version)),
            within: s.access.limit(&c.ty).cloned(),
            ..Default::default()
        };
        let r = match c.translation {
            None => {
                made += 1;
                b.create_translation(&c.ty, c.id, &p.lang, ch, c.up_to_date(), &actor)
                    .await
            }
            Some((id, version)) => {
                changed += 1;
                b.save(&c.ty, id, version, &ch, &actor).await.map(|d| {
                    staged += usize::from(d.is_staged());
                    d.into_item()
                })
            }
        };
        if let Err(e) = r {
            return bad(format!(
                "{} #{}: {}. Nothing was imported.",
                c.ty,
                c.id,
                crate::contrib::bulk::why(e)
            ));
        }
    }
    let note = format!(
        "XLIFF import into {}: {} unit(s), {made} translation(s) made, {changed} changed ({staged} staged over live pages){}",
        p.lang,
        p.units,
        if with_stale {
            ", stale units included"
        } else {
            ""
        }
    );
    let ev = Event {
        id: engine_content::lifecycle::random_hex(8),
        source: "translations",
        object_type: "translation_import".into(),
        object_id: batch.clone(),
        action: LAction::Create,
        actor: actor.clone(),
        before: None,
        after: None,
        note: Some(note),
        locale: Some(p.lang.clone()),
        group: None,
        sensitive: Vec::new(),
    };
    match b.tx() {
        Ok(tx) => {
            if let Err(e) = engine_content::lifecycle::audit::write(tx, &ev).await {
                return a.error(&s, e);
            }
        }
        Err(e) => return a.error(&s, e),
    }
    if let Err(e) = b.commit().await {
        return bad(format!(
            "{}. Nothing was imported.",
            crate::contrib::bulk::why(e)
        ));
    }
    a.flash_to(
        &format!("/admin/translations/?lang={}#tr-list", p.lang),
        engine_core::flash::Flash::success("admin-xl-imported"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A vendor's file holds no `sensitive` value.
    #[test]
    fn sensitive_fields_are_not_for_vendors() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("types")).unwrap();
        std::fs::write(
            dir.path().join("types/person.toml"),
            "label = \"Person\"\n[[fields]]\nname = \"title\"\ntype = \"text\"\n\
             [[fields]]\nname = \"note\"\ntype = \"text\"\nsensitive = true\n",
        )
        .unwrap();
        let reg = engine_content::Registry::load(dir.path()).unwrap();
        let names: Vec<_> = text_fields(reg.get("person").unwrap())
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(names, ["title"]);
    }
}
