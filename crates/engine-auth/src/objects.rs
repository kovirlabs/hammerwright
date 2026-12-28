//! Object-level permissions (the contrib set; `roles` feature): rights on
//! one content item for a role or one account, on top of the roles'
//! rights on the whole type. A grant only adds rights; any right needs
//! `view`. Creating is a right on a type, never on one item.
//!
//! They stay cheap:
//! * a session's [`crate::Access`] carries a summary per type ([`summary`],
//!   one query when the session is read), so the admin's menu and its
//!   checks on types cost nothing more;
//! * a list filters in SQL (`engine_content::ListQuery::granted`): no
//!   query per row;
//! * a page about one item, or a bulk action on many, reads the grants of
//!   exactly those items in one query ([`actions_on`]).

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use engine_db::{Db, Timestamp};
use serde::Serialize;

use crate::access::{Access, ObjectActions};
use crate::{Auth, sql};

/// Who a grant is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    Role(String),
    User(i64),
}

/// One grant on an item, for the admin's page.
#[derive(Debug, Clone, Serialize)]
pub struct Grant {
    pub id: i64,
    pub role: Option<String>,
    pub user_id: Option<i64>,
    pub email: Option<String>,
    pub actions: Vec<&'static str>,
    pub created_by: Option<String>,
    pub created_at: String,
}

type Flags = (bool, bool, bool, bool);

/// A grouped row of grant flags: the key (a type or an item) and
/// `bool_or` of each right.
type FlagRow<K> = (K, Option<bool>, Option<bool>, Option<bool>, Option<bool>);

fn roles_array(roles: &[String]) -> String {
    let ok: Vec<&str> = roles
        .iter()
        .map(String::as_str)
        .filter(|r| crate::roles::valid_role_name(r))
        .collect();
    format!("{{{}}}", ok.join(","))
}

/// What object grants give `user_id` (and its `roles`) on some item of
/// each type.
pub async fn summary(
    db: &Db,
    user_id: i64,
    roles: &[String],
) -> Result<BTreeMap<String, ObjectActions>> {
    let rows: Vec<FlagRow<String>> = sql::OBJECT_SUMMARY
        .bind(user_id)
        .bind(roles_array(roles))
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(t, v, e, p, d)| {
            (
                t,
                ObjectActions::from_flags(
                    v.unwrap_or(false),
                    e.unwrap_or(false),
                    p.unwrap_or(false),
                    d.unwrap_or(false),
                ),
            )
        })
        .collect())
}

/// What the grants give `access`'s account on each of `ids` (items of
/// `type_name`), in one query. Items without a grant are absent. An
/// account whose roles allow everything needs none: empty.
pub async fn actions_on(
    db: &Db,
    access: &Access,
    type_name: &str,
    ids: &[i64],
) -> Result<HashMap<i64, ObjectActions>> {
    let Some(user_id) = access.user_id else {
        return Ok(HashMap::new());
    };
    if access.sees_all_content() || ids.is_empty() || !access.objects.contains_key(type_name) {
        return Ok(HashMap::new());
    }
    let list = format!(
        "{{{}}}",
        ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
    );
    let rows: Vec<FlagRow<i64>> = sql::OBJECT_ACTIONS
        .bind(type_name)
        .bind(list)
        .bind(user_id)
        .bind(roles_array(&access.roles))
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, v, e, p, d)| {
            (
                id,
                ObjectActions::from_flags(
                    v.unwrap_or(false),
                    e.unwrap_or(false),
                    p.unwrap_or(false),
                    d.unwrap_or(false),
                ),
            )
        })
        .collect())
}

/// What the grants give `access` on one item.
pub async fn actions_on_one(
    db: &Db,
    access: &Access,
    type_name: &str,
    id: i64,
) -> Result<ObjectActions> {
    Ok(actions_on(db, access, type_name, &[id])
        .await?
        .remove(&id)
        .unwrap_or_default())
}

/// The grants on one item.
pub async fn grants_on(auth: &Auth, type_name: &str, id: i64) -> Result<Vec<Grant>> {
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        i64,
        Option<String>,
        Option<i64>,
        bool,
        bool,
        bool,
        bool,
        Option<String>,
        Timestamp,
    )> = sql::OBJECT_GRANTS_ON
        .bind(type_name)
        .bind(id)
        .fetch_all(auth.site())
        .await?;
    let people = auth
        .people(rows.iter().filter_map(|r| r.2).collect())
        .await?;
    let mut grants: Vec<Grant> = rows
        .into_iter()
        .map(|(gid, role, user_id, v, e, p, d, by, at)| Grant {
            id: gid,
            role,
            user_id,
            email: user_id.and_then(|u| Some(people.get(u)?.email.clone())),
            actions: ObjectActions::from_flags(v, e, p, d).names(),
            created_by: by,
            created_at: at.iso(),
        })
        .collect();
    // Roles first (as read), then accounts by address.
    grants.sort_by(|a, b| {
        let key = |g: &Grant| (g.role.is_none(), g.email.clone());
        key(a).cmp(&key(b))
    });
    Ok(grants)
}

/// Give `who` the rights `flags` (view, edit, publish, delete) on one item,
/// replacing what it had there. Any right gives `view` too.
pub async fn grant(
    auth: &Auth,
    type_name: &str,
    item_id: i64,
    who: &Who,
    flags: Flags,
    by: &str,
) -> Result<i64> {
    let (v, e, p, d) = flags;
    let view = v || e || p || d;
    if !view {
        anyhow::bail!("choose at least one right");
    }
    let q = match who {
        Who::Role(r) => {
            if !crate::roles::valid_role_name(r) {
                anyhow::bail!("there is no role `{r}`");
            }
            if !sql::ROLE_EXISTS.bind(r.as_str()).scalar(auth.db()).await? {
                anyhow::bail!("there is no role `{r}`");
            }
            sql::UPSERT_ROLE_GRANT
                .bind(type_name)
                .bind(item_id)
                .bind(r.as_str())
        }
        Who::User(u) => {
            if auth.people(vec![*u]).await?.get(*u).is_none() {
                anyhow::bail!("there is no account {u}");
            }
            sql::UPSERT_USER_GRANT
                .bind(type_name)
                .bind(item_id)
                .bind(*u)
        }
    };
    Ok(q.bind(view)
        .bind(e)
        .bind(p)
        .bind(d)
        .bind(by)
        .scalar(auth.site())
        .await?)
}

/// Remove one grant of an item.
pub async fn revoke(db: &Db, type_name: &str, item_id: i64, grant_id: i64) -> Result<bool> {
    Ok(sql::DELETE_OBJECT_GRANT
        .bind(grant_id)
        .bind(type_name)
        .bind(item_id)
        .execute(db)
        .await?
        > 0)
}

/// The rights of the active account `email` (the console's `--as`):
/// `None` when there is no such active account.
pub async fn access_of(auth: &Auth, email: &str) -> Result<Option<Access>> {
    let id: Option<i64> = sql::USER_ID_BY_EMAIL
        .bind(crate::normalize_email(email))
        .scalar_opt(auth.db())
        .await?;
    let Some(id) = id else { return Ok(None) };
    let active: bool = sql::USER_IS_ACTIVE.bind(id).scalar(auth.db()).await?;
    if !active {
        return Ok(None);
    }
    Ok(Some(crate::roles::access_for(auth, id).await?))
}

/// Remove every grant of an item (it was deleted).
pub async fn forget_item(db: &Db, type_name: &str, item_id: i64) -> Result<()> {
    sql::DELETE_ITEM_GRANTS
        .bind(type_name)
        .bind(item_id)
        .execute(db)
        .await?;
    Ok(())
}
