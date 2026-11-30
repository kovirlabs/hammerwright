//! CSV export and import of a content type's items. The export takes the
//! list's filters and only the items and fields the user may see; its
//! cells are defused against spreadsheet formulas. The import checks
//! every row first (the preview, which is all a dry run does) and saves
//! the rest through the content store, one item at a time with one batch
//! id, reporting each row that failed and why.

use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::{Action, FieldAccess};
use engine_content::exchange;
use engine_content::store::{Key, ListQuery, SaveError};
use minijinja::context;

use crate::Admin;

/// Items read per query while exporting.
const CHUNK: i64 = 1000;

pub(crate) async fn export(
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
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    if !s.access.can_some(&t.name, Action::View) {
        return a.not_found(&s);
    }
    let f = super::ListFilters::from_pairs(&t, &pairs, &s.access);
    let mut lq: ListQuery = f.query(&t, &s.access);
    lq.order = "oldest".into();
    let max = engine_content::csv::Limits::for_machine().max_rows;
    let mut items = Vec::new();
    loop {
        lq.limit = Some(CHUNK);
        lq.offset = items.len() as i64;
        let page = match a.store().list(&t.name, &lq).await {
            Ok(p) => p,
            Err(e) => return a.error(&s, e),
        };
        let n = page.len();
        items.extend(page);
        if (n as i64) < CHUNK || items.len() >= max {
            break;
        }
    }
    items.truncate(max);
    // Field rights: the roles' on the type, narrowed for each item by its
    // object grants (which open the item, never a field the type's rights
    // hide). A column is there when the user may see that field on some
    // exported item; a cell the user may not see on its item is empty.
    let ids: Vec<i64> = items.iter().map(|i| i.id).collect();
    let grants = match super::item_grants(&a, &s, &t.name, &ids).await {
        Ok(g) => g,
        Err(e) => return a.error(&s, e),
    };
    let per_item: std::collections::HashMap<i64, engine_auth::Access> = items
        .iter()
        .map(|i| {
            let g = grants.get(&i.id).copied().unwrap_or_default();
            (i.id, s.access.for_item(&t.name, g))
        })
        .collect();
    let sees = |acc: &engine_auth::Access, n: &str| {
        acc.field(&t.name, n, Action::View) != FieldAccess::None
    };
    let cols = exchange::columns(&t, |n| {
        sees(&s.access, n) || per_item.values().any(|acc| sees(acc, n))
    });
    let csv = exchange::to_csv_with(&t, &items, &cols, |item, field| {
        per_item.get(&item.id).is_some_and(|acc| sees(acc, field))
    });
    super::csv_response(&t.name, csv)
}

pub(crate) async fn import_form(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(ty): Path<String>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    if !(s.access.can(&t.name, Action::Create) || s.access.can(&t.name, Action::Edit)) {
        return a.forbidden(&s, &format!("import {} items", t.name));
    }
    let limits = engine_content::csv::Limits::for_machine();
    a.page(
        StatusCode::OK,
        "admin/import.html",
        a.base(&s, &format!("Import {}", t.label)),
        context! {
            what => t.label,
            action => format!("/admin/content/{ty}/import/"),
            back => format!("/admin/content/{ty}/"),
            columns => exchange::columns(&t, |n| s.access.field(&t.name, n, Action::Edit) == FieldAccess::Write),
            max_kib => limits.max_bytes / 1024, max_rows => limits.max_rows,
            dry_run => true,
        },
    )
}

pub(crate) async fn import(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(ty): Path<String>,
    mp: Multipart,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    // The CSRF check of a multipart form: its `_csrf` part (sent before
    // the file).
    let (up, token) = super::read_upload(mp).await;
    let form = engine_auth::web::FormData(vec![("_csrf".into(), token)]);
    if !engine_auth::web::csrf_ok(&s, &headers, &form) {
        return engine_auth::web::forbidden_csrf(a.ui());
    }
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    if !(s.access.can(&t.name, Action::Create) || s.access.can_some(&t.name, Action::Edit)) {
        return a.forbidden(&s, &format!("import {} items", t.name));
    }
    let back = format!("/admin/content/{ty}/");
    let action = format!("/admin/content/{ty}/import/");
    let refuse = |msg: String| {
        a.page(
            StatusCode::UNPROCESSABLE_ENTITY,
            "admin/import.html",
            a.base(&s, &format!("Import {}", t.label)),
            context! {
                what => t.label, action, back, error => msg, dry_run => true,
                max_kib => engine_content::csv::Limits::for_machine().max_bytes / 1024,
                max_rows => engine_content::csv::Limits::for_machine().max_rows,
            },
        )
    };
    let up = match up {
        Ok(u) => u,
        Err(e) => return refuse(e),
    };
    let table =
        match engine_content::csv::parse(&up.text, &engine_content::csv::Limits::for_machine()) {
            Ok(t) => t,
            Err(e) => return refuse(e),
        };
    // Field rights: the roles' (an object grant to edit opens every field
    // of that item, checked per row below).
    // A column the user can write nowhere is refused for the whole file;
    // each row is then checked against its own item's rights below.
    let writable = |n: &str| {
        s.access.field(&t.name, n, Action::Edit) == FieldAccess::Write
            || s.access.field(&t.name, n, Action::Create) == FieldAccess::Write
            || s.access.objects.contains_key(&t.name)
    };
    let mut rows = match exchange::check(a.store(), &t, &table, writable) {
        Ok(r) => r,
        Err(e) => return refuse(e),
    };
    // Rights per row: one query for the items' grants.
    let ids: Vec<i64> = rows.iter().filter_map(|r| r.id).collect();
    let grants = match super::item_grants(&a, &s, &t.name, &ids).await {
        Ok(g) => g,
        Err(e) => return a.error(&s, e),
    };
    for r in &mut rows {
        let acc = match r.id {
            Some(id) => s
                .access
                .for_item(&t.name, grants.get(&id).copied().unwrap_or_default()),
            None => s.access.clone(),
        };
        let (right, word) = match r.id {
            Some(_) => (Action::Edit, "change"),
            None => (Action::Create, "create"),
        };
        if !acc.can(&t.name, right) {
            r.errors.push((
                "_".into(),
                format!("your roles do not allow you to {word} it"),
            ));
        }
        // Every field the row changes, against that item's field rights.
        let blocked: Vec<String> = r
            .changes
            .fields
            .iter()
            .map(|(f, _)| f.clone())
            .filter(|f| acc.field(&t.name, f, right) != FieldAccess::Write)
            .collect();
        if !blocked.is_empty() {
            r.errors.push((
                "_".into(),
                format!(
                    "your roles do not allow you to change {} of this item",
                    blocked
                        .iter()
                        .map(|f| format!("`{f}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        if r.changes.status.is_some() && !acc.can(&t.name, Action::Publish) {
            r.errors.push((
                "status".into(),
                "your roles do not allow you to publish or unpublish".into(),
            ));
        }
    }
    let batch = engine_content::lifecycle::new_batch();
    let actor = Admin::actor(&s, &headers).with_batch(batch.clone());
    let mut results = Vec::new();
    let (mut saved, mut failed) = (0usize, 0usize);
    for r in &rows {
        if !r.errors.is_empty() {
            failed += 1;
            results.push(context! { line => r.line, label => r.label, outcome => "failed", why => super::errors_text(&r.errors) });
            continue;
        }
        if up.dry_run {
            let outcome = if r.id.is_some() {
                "would update"
            } else {
                "would create"
            };
            results.push(context! { line => r.line, label => r.label, outcome });
            continue;
        }
        let out = match r.id {
            Some(id) => match a.store().get(&t.name, &Key::Id(id), None).await {
                Ok(Some(item)) => a
                    .store()
                    .update(&t.name, id, item.version, &r.changes, &actor)
                    .await
                    .map(|_| "updated"),
                Ok(None) => Err(SaveError::NotFound {
                    content_type: t.name.clone(),
                    key: format!("#{id}"),
                }),
                Err(e) => Err(SaveError::Other(e)),
            },
            None => a
                .store()
                .create(&t.name, &r.changes, &actor)
                .await
                .map(|_| "created"),
        };
        match out {
            Ok(o) => {
                saved += 1;
                results.push(context! { line => r.line, label => r.label, outcome => o });
            }
            Err(e) => {
                failed += 1;
                results.push(context! { line => r.line, label => r.label, outcome => "failed", why => super::bulk::why(e) });
            }
        }
    }
    let summary = if up.dry_run {
        format!(
            "Dry run: {} row{} checked, {} would be saved, {} with errors. Nothing was saved.",
            rows.len(),
            if rows.len() == 1 { "" } else { "s" },
            rows.len() - failed,
            failed
        )
    } else {
        format!("{saved} row(s) saved, {failed} failed.")
    };
    a.page(
        if failed > 0 {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::OK
        },
        "admin/import_result.html",
        a.base(&s, &format!("Import {}", t.label)),
        context! {
            what => t.label, summary, results, dry_run => up.dry_run,
            batch => (!up.dry_run).then_some(batch.clone()),
            audit => format!("/admin/audit/?batch={batch}"),
            again => action, back,
        },
    )
}
