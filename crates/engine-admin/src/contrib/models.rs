//! CSV export and import of the site crate's app models (administrators).
//! Rows are saved through `engine_lifecycle::model::Models`, so each model's
//! rules, hooks, the audit log and webhooks apply; a row with the key
//! column updates that row, one without creates one.

use axum::extract::{Multipart, Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_content::lifecycle::model::{Models, SaveError};
use minijinja::{Value, context};
use serde_json::{Map, Value as Json};

use crate::Admin;

const CHUNK: i64 = 1000;

fn models(a: &Admin) -> Models {
    Models::new(a.store().db().clone())
}

/// Developer, admin and super-admin (D039).
fn admin_only(a: &Admin, s: &engine_auth::Session) -> Result<(), Box<Response>> {
    if s.access.can_develop() {
        Ok(())
    } else {
        Err(Box::new(a.forbidden(s, "export or import app models")))
    }
}

fn known(a: &Admin, name: &str) -> Option<std::sync::Arc<engine_content::lifecycle::model::Model>> {
    engine_content::lifecycle::of(a.store().db())
        .find_model(name)
        .cloned()
}

pub(crate) async fn list(State(a): State<Admin>, headers: HeaderMap, uri: Uri) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let list: Vec<Value> = engine_content::lifecycle::of(a.store().db())
        .models()
        .iter()
        .map(|m| context! { name => m.name, table => m.table, key => m.key })
        .collect();
    a.page(
        StatusCode::OK,
        "admin/models.html",
        a.base(&s, "App models"),
        context! { models => list },
    )
}

/// A column's value as a cell (text as it is, everything else as JSON).
fn cell(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub(crate) async fn export(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let Some(m) = known(&a, &name) else {
        return a.not_found(&s);
    };
    let ms = models(&a);
    let cols = match ms.columns_of(&name).await {
        Ok(c) => c,
        Err(e) => return a.error(&s, anyhow::anyhow!("{e}")),
    };
    // Secrets are never exported (named like one, or declared).
    let sensitive = m.sensitive();
    let cols: Vec<String> = cols
        .into_iter()
        .filter(|c| !engine_content::lifecycle::audit::is_secret(c, &sensitive))
        .collect();
    let names: Vec<&str> = cols.iter().map(String::as_str).collect();
    let mut w = engine_content::csv::Writer::new(&names);
    let max = engine_content::csv::Limits::for_machine().max_rows;
    let mut n = 0usize;
    loop {
        let rows = match ms.list(&name, CHUNK, n as i64).await {
            Ok(r) => r,
            Err(e) => return a.error(&s, anyhow::anyhow!("{e}")),
        };
        let got = rows.len();
        for r in rows {
            let cells: Vec<String> = cols
                .iter()
                .map(|c| cell(r.get(c).unwrap_or(&Json::Null)))
                .collect();
            let refs: Vec<&str> = cells.iter().map(String::as_str).collect();
            w.row(&refs);
        }
        n += got;
        if (got as i64) < CHUNK || n >= max {
            break;
        }
    }
    super::csv_response(&name, w.finish())
}

fn import_page(
    a: &Admin,
    s: &engine_auth::Session,
    name: &str,
    status: StatusCode,
    error: Option<String>,
) -> Response {
    let limits = engine_content::csv::Limits::for_machine();
    a.page(
        status,
        "admin/import.html",
        a.base(s, &format!("Import {name}")),
        context! {
            what => name, action => format!("/admin/models/{name}/import/"),
            back => "/admin/models/",
            max_kib => limits.max_bytes / 1024, max_rows => limits.max_rows,
            error, dry_run => true,
        },
    )
}

pub(crate) async fn import_form(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    if known(&a, &name).is_none() {
        return a.not_found(&s);
    }
    import_page(&a, &s, &name, StatusCode::OK, None)
}

pub(crate) async fn import(
    State(a): State<Admin>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
    mp: Multipart,
) -> Response {
    let s = match a.require(&headers, &uri).await {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let (up, token) = super::read_upload(mp).await;
    if !engine_auth::web::csrf_ok(
        &s,
        &headers,
        &engine_auth::web::FormData(vec![("_csrf".into(), token)]),
    ) {
        return engine_auth::web::forbidden_csrf(a.ui());
    }
    if let Err(r) = admin_only(&a, &s) {
        return *r;
    }
    let Some(m) = known(&a, &name) else {
        return a.not_found(&s);
    };
    let up = match up {
        Ok(u) => u,
        Err(e) => return import_page(&a, &s, &name, StatusCode::UNPROCESSABLE_ENTITY, Some(e)),
    };
    let table =
        match engine_content::csv::parse(&up.text, &engine_content::csv::Limits::for_machine()) {
            Ok(t) => t,
            Err(e) => {
                return import_page(&a, &s, &name, StatusCode::UNPROCESSABLE_ENTITY, Some(e));
            }
        };
    let ms = models(&a);
    let batch = engine_content::lifecycle::new_batch();
    let actor = Admin::actor(&s, &headers).with_batch(batch.clone());
    let mut results = Vec::new();
    let mut failed = 0usize;
    for (line, cells) in &table.rows {
        let mut key: Option<i64> = None;
        let mut values = Map::new();
        let mut errors: Vec<(String, String)> = Vec::new();
        for (h, v) in table.header.iter().zip(cells) {
            if h == &m.key {
                if !v.trim().is_empty() {
                    match v.trim().parse() {
                        Ok(k) => key = Some(k),
                        Err(_) => errors.push((h.clone(), "must be a whole number".into())),
                    }
                }
                continue;
            }
            // An empty cell is NULL; the database converts the text of
            // every other one to its column's type.
            let val = if v.is_empty() {
                Json::Null
            } else {
                Json::String(v.clone())
            };
            values.insert(h.clone(), val);
        }
        let label = key.map_or_else(|| format!("line {line}"), |k| format!("#{k}"));
        if errors.is_empty() {
            match ms.check_values(&name, &values, key.is_some()).await {
                Ok(e) => errors.extend(e.0),
                Err(e) => errors.push(("_".into(), e.to_string())),
            }
        }
        if !errors.is_empty() {
            failed += 1;
            results.push(
                context! { line, label, outcome => "failed", why => super::errors_text(&errors) },
            );
            continue;
        }
        if up.dry_run {
            let outcome = if key.is_some() {
                "would update"
            } else {
                "would create"
            };
            results.push(context! { line, label, outcome });
            continue;
        }
        let saved = match key {
            Some(k) => ms
                .update(&name, k, Json::Object(values), &actor)
                .await
                .map(|_| "updated"),
            None => ms
                .create(&name, Json::Object(values), &actor)
                .await
                .map(|_| "created"),
        };
        match saved {
            Ok(o) => results.push(context! { line, label, outcome => o }),
            Err(e) => {
                failed += 1;
                let why = match e {
                    SaveError::Invalid(f) => format!("Not valid: {f}."),
                    SaveError::NotFound { .. } => "There is no such row.".into(),
                    SaveError::Other(e) => {
                        eprintln!("admin: model import: {e:#}");
                        if engine_core::storage::is_full(&e) {
                            "The server is out of storage space.".into()
                        } else {
                            "The server could not save it.".into()
                        }
                    }
                };
                results.push(context! { line, label, outcome => "failed", why });
            }
        }
    }
    let summary = if up.dry_run {
        format!(
            "Dry run: {} row(s) checked, {} would be saved, {failed} with errors. Nothing was saved.",
            results.len(),
            results.len() - failed
        )
    } else {
        format!("{} row(s) saved, {failed} failed.", results.len() - failed)
    };
    a.page(
        if failed > 0 {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::OK
        },
        "admin/import_result.html",
        a.base(&s, &format!("Import {name}")),
        context! {
            what => name, summary, results, dry_run => up.dry_run,
            batch => (!up.dry_run).then_some(batch.clone()),
            audit => format!("/admin/audit/?batch={batch}"),
            again => format!("/admin/models/{name}/import/"), back => "/admin/models/",
        },
    )
}
