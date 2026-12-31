//! Bulk actions on a list's selected items: publish, unpublish, archive,
//! restore from the archive, delete, set a field. Each item goes through the content store on its own
//! (validation, hooks, its audit row and its webhook events), with one
//! batch id shared by all of them; one item's failure never stops the
//! others, and the result screen lists what failed and why.

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use engine_auth::web::FormData;
use engine_auth::{Action, FieldAccess};
use engine_content::store::{Archived, Changes, ListQuery, SaveError, Status};
use minijinja::context;
use serde_json::Value as Json;

use crate::Admin;
use crate::content::title_of;

/// The most items one bulk action takes.
pub(crate) const MAX_ITEMS: usize = 500;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Publish,
    Unpublish,
    Archive,
    Restore,
    Delete,
    Set,
}

impl Op {
    fn parse(s: &str) -> Option<Op> {
        Some(match s {
            "publish" => Op::Publish,
            "unpublish" => Op::Unpublish,
            "archive" => Op::Archive,
            "restore" => Op::Restore,
            "delete" => Op::Delete,
            "set" => Op::Set,
            _ => return None,
        })
    }
    fn right(self) -> Action {
        match self {
            Op::Publish | Op::Unpublish | Op::Archive | Op::Restore => Action::Publish,
            Op::Delete => Action::Delete,
            Op::Set => Action::Edit,
        }
    }
    fn done(self) -> &'static str {
        match self {
            Op::Publish => "published",
            Op::Unpublish => "unpublished",
            Op::Archive => "archived",
            Op::Restore => "restored as drafts",
            Op::Delete => "deleted",
            Op::Set => "changed",
        }
    }
}

pub(crate) async fn run(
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
    let Some(t) = a.store().registry().get(&ty).cloned() else {
        return a.not_found(&s);
    };
    if !s.access.can_some(&t.name, Action::View) {
        return a.not_found(&s);
    }
    let list_url = super::back_to(form.get("back"), &format!("/admin/content/{ty}/"));
    let Some(op) = form.get("action").and_then(Op::parse) else {
        return a.flash_to(
            &list_url,
            engine_core::flash::Flash::warning("Choose what to do with the selected items."),
        );
    };
    let mut ids: Vec<i64> = form
        .0
        .iter()
        .filter(|(k, _)| k == "ids")
        .filter_map(|(_, v)| v.parse().ok())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return a.flash_to(
            &list_url,
            engine_core::flash::Flash::warning("Select at least one item first."),
        );
    }
    if ids.len() > MAX_ITEMS {
        return a.message(
            &s,
            StatusCode::BAD_REQUEST,
            "Too many items",
            &format!("A bulk action takes at most {MAX_ITEMS} items at once."),
        );
    }
    if !s.access.can_some(&t.name, op.right()) {
        return a.forbidden(&s, &format!("{} {} items", op.right().as_str(), t.name));
    }
    // Publishing in bulk needs the same fresh credential check as
    // publishing one item (R17).
    if op == Op::Publish
        && let Some(r) = a.publish_recheck(&s, &list_url).await
    {
        return r;
    }
    // "Set": the field and its value, checked like any save below.
    let set = if op == Op::Set {
        let field = form.get("field").unwrap_or("").to_string();
        match t.field(&field) {
            Some(fd) if super::inline_kind(fd.kind) => {
                Some((field, form.get("value").unwrap_or("").to_string()))
            }
            _ => {
                return a.flash_to(
                    &list_url,
                    engine_core::flash::Flash::warning("Choose a field to set."),
                );
            }
        }
    } else {
        None
    };
    // The items, in one query, and their object grants, in another.
    let items = match a
        .store()
        .list(
            &t.name,
            &ListQuery {
                status: None,
                ids: Some(ids.clone()),
                order: "updated".into(),
                archived: Archived::Any,
                ..Default::default()
            },
        )
        .await
    {
        Ok(i) => i,
        Err(e) => return a.error(&s, e),
    };
    // Each item's rights before anything is shown or done: an item the
    // user may not see, or may not act on, is never listed by its title
    // or status (not even on the confirmation page), only counted as not
    // permitted by its number.
    let rights = match super::rights_on(&a, &s.access, &t.name, &ids).await {
        Ok(r) => r,
        Err(e) => return a.error(&s, e),
    };
    let (permitted, refused) = split_permitted(&rights, &t.name, op.right(), &ids, &items);
    // The drafts staged over them: what the action is done to.
    let staged = match a.store().staged_versions(&t.name, &ids).await {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let archived = match a.store().archived(&t.name, &ids).await {
        Ok(v) => v,
        Err(e) => return a.error(&s, e),
    };
    let staged_over = |i: &engine_content::store::Item| {
        staged
            .get(&i.id)
            .copied()
            .filter(|_| i.status == Status::Published)
    };
    let refused_rows: Vec<_> = refused
        .iter()
        .map(|id| context! { title => format!("#{id}"), why => NOT_PERMITTED })
        .collect();
    // Deleting needs a second, deliberate step.
    if op == Op::Delete && form.get("confirm") != Some("yes") {
        let rows: Vec<_> = permitted
            .iter()
            .map(|(i, _)| {
                context! { id => i.id, title => title_of(&t, i), status => i.status.as_str(),
                staged => staged.contains_key(&i.id) }
            })
            .collect();
        return a.page(
            StatusCode::OK,
            "admin/bulk_confirm.html",
            a.base(&s, &format!("Delete {} items", rows.len())),
            context! {
                ty => context! { name => t.name, label => t.label }, rows,
                refused => refused.len(), back => list_url,
            },
        );
    }
    // Each save holds the role's limits itself too: a hook, or somebody
    // else's change since the check above, takes no item across them.
    let within = s.access.limit(&t.name).cloned();
    let batch = engine_content::lifecycle::new_batch();
    let actor = Admin::actor(&s, &headers).with_batch(batch.clone());
    let mut done = Vec::new();
    let mut n_staged = 0usize;
    let mut skipped = Vec::new();
    let mut failed = refused_rows;
    for (item, acc) in &permitted {
        let item = *item;
        let title = title_of(&t, item);
        let over = staged_over(item);
        let version = over.unwrap_or(item.version);
        let r = match op {
            Op::Publish | Op::Unpublish => {
                let want = if op == Op::Publish {
                    Status::Published
                } else {
                    Status::Draft
                };
                if item.status == want && !(op == Op::Publish && over.is_some()) {
                    skipped.push(
                        context! { title, why => format!("It was already {}.", want.as_str()) },
                    );
                    continue;
                }
                a.store()
                    .save(
                        &t.name,
                        item.id,
                        version,
                        &Changes {
                            within: within.clone(),
                            ..Changes::default().status(want)
                        },
                        &actor,
                    )
                    .await
                    .map(|_| false)
            }
            Op::Archive | Op::Restore => {
                let there = archived.contains_key(&item.id);
                if there == (op == Op::Archive) {
                    let why = match there {
                        true => "It was already in the archive.",
                        false => "It is not in the archive.",
                    };
                    skipped.push(context! { title, why });
                    continue;
                }
                let r = match op {
                    Op::Archive => a.store().archive(&t.name, item.id, version, &actor).await,
                    _ => a.store().unarchive(&t.name, item.id, version, &actor).await,
                };
                r.map(|_| false)
            }
            Op::Delete => {
                let r = a
                    .store()
                    .delete(&t.name, item.id, Some(version), &actor)
                    .await;
                if r.is_ok() {
                    super::forget_grants(&a, &t.name, item.id).await;
                }
                r.map(|()| false)
            }
            Op::Set => {
                let (field, value) = set.clone().expect("set has its field");
                if acc.field(&t.name, &field, Action::Edit) != FieldAccess::Write {
                    failed.push(context! { title, why => format!("Your roles do not allow you to change `{field}`.") });
                    continue;
                }
                a.store()
                    .save(
                        &t.name,
                        item.id,
                        version,
                        &Changes {
                            within: within.clone(),
                            ..Changes::default().set(&field, Json::String(value))
                        },
                        &actor,
                    )
                    .await
                    .map(|d| d.is_staged())
            }
        };
        match r {
            Ok(staged) => {
                n_staged += usize::from(staged);
                done.push(context! { title, staged });
            }
            Err(e) => failed.push(context! { title, why => why(e) }),
        }
    }
    let summary = format!(
        "{} item{} {}{}{}.",
        done.len(),
        if done.len() == 1 { "" } else { "s" },
        op.done(),
        if skipped.is_empty() {
            String::new()
        } else {
            format!(", {} left as they were", skipped.len())
        },
        if failed.is_empty() {
            String::new()
        } else {
            format!(", {} failed", failed.len())
        },
    );
    let status = if failed.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    a.page(
        status,
        "admin/bulk_result.html",
        a.base(&s, "Bulk action"),
        context! {
            ty => context! { name => t.name, label => t.label },
            summary, n_staged, done, skipped, failed, batch,
            audit => format!("/admin/audit/?batch={batch}"),
            back => list_url,
        },
    )
}

/// What the result screen says of an item the user may not see or act on
/// (or that does not exist: the two are not told apart).
pub(crate) const NOT_PERMITTED: &str = "Not permitted (or no such item).";

/// The selected items the user may see and do `right` on, with their
/// rights; the numbers of the others (not found, not visible, not
/// allowed), which are never shown by title.
pub(crate) fn split_permitted<'a>(
    rights: &super::Rights,
    ty: &str,
    right: Action,
    ids: &[i64],
    items: &'a [engine_content::store::Item],
) -> (
    Vec<(&'a engine_content::store::Item, engine_auth::Access)>,
    Vec<i64>,
) {
    let mut ok = Vec::new();
    let mut refused = Vec::new();
    for id in ids {
        let acc = rights.on(*id);
        match items.iter().find(|i| i.id == *id) {
            Some(item) if acc.can(ty, Action::View) && acc.can(ty, right) => ok.push((item, acc)),
            _ => refused.push(*id),
        }
    }
    (ok, refused)
}

/// Why one item's save failed, for the result screen.
pub(crate) fn why(e: SaveError) -> String {
    match e {
        SaveError::Invalid(v) => format!("Not valid: {v}."),
        SaveError::Conflict { .. } => {
            "Someone changed it meanwhile; it was left as they saved it.".into()
        }
        SaveError::NotFound { .. } => "It was deleted meanwhile.".into(),
        SaveError::Held(_) => engine_core::i18n::t("admin-holds-item-kept", &[]),
        SaveError::Other(e) => {
            eprintln!("admin: bulk action: {e:#}");
            if engine_db::health::is_unavailable_any(&e) {
                "The database could not be reached; it was not changed.".into()
            } else if engine_core::storage::is_full(&e) {
                "The server is out of storage space; it was not changed.".into()
            } else {
                "The server could not save it; it was not changed.".into()
            }
        }
    }
}
