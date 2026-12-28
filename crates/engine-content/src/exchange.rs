//! CSV export and import of a content type's items (the contrib set):
//! the columns, the cells, and the checks an import makes before it saves
//! anything. The admin and `engine content export|import` drive it; every
//! save goes through the [`Store`] (validation, hooks, the audit log and
//! webhooks), one item at a time.
//!
//! Columns: `id`, `slug`, `status`, then the type's fields in order.
//! `terms` are names separated by commas, relations and media are ids,
//! booleans `true`/`false`, `blocks` their JSON. On import every column is
//! optional except that a row without `id` creates an item: a column that
//! is there sets its field (an empty cell empties it), a column that is not
//! leaves the field alone.

use serde::Serialize;
use serde_json::Value as Json;

use crate::csv::{Table, Writer};
use crate::store::{Actor, Changes, Item, Key, Saved, Status};
use crate::types::{FieldKind, TypeDef};
use crate::{Store, slug};

/// The columns an export of `t` has, of the fields `visible` allows.
pub fn columns(t: &TypeDef, visible: impl Fn(&str) -> bool) -> Vec<String> {
    let mut c = vec!["id".to_string(), "slug".into(), "status".into()];
    c.extend(
        t.fields
            .iter()
            .filter(|f| visible(&f.name))
            .map(|f| f.name.clone()),
    );
    c
}

/// One field's value as a cell.
pub fn cell(kind: FieldKind, v: &Json) -> String {
    match (kind, v) {
        (_, Json::Null) => String::new(),
        (FieldKind::Terms, Json::Array(a)) => a
            .iter()
            .filter_map(|t| match t {
                Json::String(s) => Some(s.clone()),
                o => o.get("name").and_then(Json::as_str).map(str::to_string),
            })
            .collect::<Vec<_>>()
            .join(", "),
        (FieldKind::Blocks, v) => v.to_string(),
        (_, Json::String(s)) => s.clone(),
        (_, Json::Bool(b)) => b.to_string(),
        (_, other) => other.to_string(),
    }
}

/// `items` as CSV with `columns` (from [`columns`]).
pub fn to_csv(t: &TypeDef, items: &[Item], columns: &[String]) -> String {
    to_csv_with(t, items, columns, |_, _| true)
}

/// [`to_csv`], with the cells of fields `visible` says no to for their
/// item left empty (field rights narrowed per item).
pub fn to_csv_with(
    t: &TypeDef,
    items: &[Item],
    columns: &[String],
    visible: impl Fn(&Item, &str) -> bool,
) -> String {
    let names: Vec<&str> = columns.iter().map(String::as_str).collect();
    let mut w = Writer::new(&names);
    for it in items {
        let cells: Vec<String> = columns
            .iter()
            .map(|c| match c.as_str() {
                "id" => it.id.to_string(),
                "slug" => it.slug.clone(),
                "status" => it.status.as_str().to_string(),
                f if !visible(it, f) => String::new(),
                f => t
                    .field(f)
                    .map(|fd| cell(fd.kind, it.fields.get(f).unwrap_or(&Json::Null)))
                    .unwrap_or_default(),
            })
            .collect();
        let refs: Vec<&str> = cells.iter().map(String::as_str).collect();
        w.row(&refs);
    }
    w.finish()
}

/// One row of an import, checked.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    /// The CSV line it starts on.
    pub line: usize,
    /// The item it updates (`id` column), or `None` to create one.
    pub id: Option<i64>,
    #[serde(skip)]
    pub changes: Changes,
    /// A short label for the result screen (title or slug).
    pub label: String,
    /// Field errors; a row with any is not saved.
    pub errors: Vec<(String, String)>,
}

/// Check every row of `table` for type `t` with the same field rules a
/// save uses ([`Store::validate_changes`]), and the `id`, `slug` and
/// `status` columns. `writable` says which fields the importer may write
/// (a column of any other field is an error for the whole file).
pub fn check(
    store: &Store,
    t: &TypeDef,
    table: &Table,
    writable: impl Fn(&str) -> bool,
) -> Result<Vec<Row>, String> {
    for h in &table.header {
        match h.as_str() {
            "id" | "slug" | "status" => {}
            f => match t.field(f) {
                None => {
                    return Err(format!(
                        "the column `{f}` is not a field of `{}` (columns: id, slug, status, {})",
                        t.name,
                        t.fields
                            .iter()
                            .map(|f| f.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                Some(_) if !writable(f) => {
                    return Err(format!(
                        "the column `{f}`: your roles do not allow you to change that field"
                    ));
                }
                Some(_) => {}
            },
        }
    }
    let mut out = Vec::with_capacity(table.rows.len());
    for (line, cells) in &table.rows {
        let mut errors = Vec::new();
        let mut ch = Changes::default();
        let mut id = None;
        for (h, v) in table.header.iter().zip(cells) {
            let v = v.trim_end_matches(['\r', '\n']);
            match h.as_str() {
                "id" => {
                    if !v.trim().is_empty() {
                        match v.trim().parse::<i64>() {
                            Ok(n) if n > 0 => id = Some(n),
                            _ => errors.push(("id".into(), "must be an item's number".into())),
                        }
                    }
                }
                "slug" => {
                    let s = v.trim();
                    if !s.is_empty() {
                        if slug::is_valid(s) {
                            ch.slug = Some(s.to_string());
                        } else {
                            errors.push((
                                "slug".into(),
                                "must be lowercase letters and digits in words joined by `-`"
                                    .into(),
                            ));
                        }
                    }
                }
                "status" => match v.trim() {
                    "" => {}
                    s => match Status::parse(s) {
                        Some(st) => ch.status = Some(st),
                        None => errors.push(("status".into(), "must be draft or published".into())),
                    },
                },
                f => ch.fields.push((f.to_string(), Json::String(v.to_string()))),
            }
        }
        // The same rules as a save (an update checks only the given
        // fields; a create, every field).
        let check_ch = if id.is_some() {
            ch.clone()
        } else {
            let mut all = ch.clone();
            for f in &t.fields {
                if !all.fields.iter().any(|(n, _)| n == &f.name) {
                    all.fields.push((f.name.clone(), Json::Null));
                }
            }
            all
        };
        if let Err(e) = store.validate_changes(&t.name, &check_ch) {
            match e {
                crate::SaveError::Invalid(v) => errors.extend(v.0),
                other => errors.push(("_".into(), other.to_string())),
            }
        }
        let label = t
            .title_field
            .as_ref()
            .and_then(|f| ch.fields.iter().find(|(n, _)| n == f))
            .and_then(|(_, v)| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| ch.slug.clone())
            .or_else(|| id.map(|i| format!("#{i}")))
            .unwrap_or_else(|| format!("line {line}"));
        out.push(Row {
            line: *line,
            id,
            changes: ch,
            label,
            errors,
        });
    }
    Ok(out)
}

/// Save a checked row: create its item, or [`Store::save`] it over the
/// draft as it is now. The status an exported row carries is what its item
/// is, so `published` on a live item stages like any other change; with
/// `publish` the change goes live at once.
pub async fn save_row(
    store: &Store,
    type_name: &str,
    row: &Row,
    publish: bool,
    actor: &Actor,
) -> Result<Saved, crate::SaveError> {
    let Some(id) = row.id else {
        let item = store.create(type_name, &row.changes, actor).await?;
        return Ok(Saved::Row(item));
    };
    let Some(w) = store.working(type_name, &Key::Id(id)).await? else {
        return Err(crate::SaveError::NotFound {
            content_type: type_name.to_string(),
            key: format!("#{id}"),
        });
    };
    let mut ch = row.changes.clone();
    if w.live.status == Status::Published && ch.status == Some(Status::Published) {
        ch.status = None;
    }
    if publish && ch.status.is_none() {
        ch.status = Some(Status::Published);
    }
    store
        .save(type_name, id, w.draft().version, &ch, actor)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_of_each_kind() {
        assert_eq!(cell(FieldKind::Text, &Json::Null), "");
        assert_eq!(cell(FieldKind::Integer, &serde_json::json!(12)), "12");
        assert_eq!(cell(FieldKind::Boolean, &serde_json::json!(true)), "true");
        assert_eq!(
            cell(
                FieldKind::Terms,
                &serde_json::json!([{"id": 1, "slug": "rust", "name": "Rust"}, {"name": "Web"}])
            ),
            "Rust, Web"
        );
        assert_eq!(
            cell(FieldKind::Blocks, &serde_json::json!([{"type": "q"}])),
            "[{\"type\":\"q\"}]"
        );
    }
}
