//! Legal holds (spec v1.3; docs: "Retention and legal holds"): a named hold
//! with a reason on a form (and all its submissions), one submission or one
//! content item. While it stands the database itself refuses to delete what
//! it names (`lifecycle/0007_legal_holds` and the stores' triggers), so
//! every delete path is covered without asking here; [`refusal`] recognises
//! that refusal.
//!
//! Who may set and lift is the caller's rule: the admin, for admins and
//! super-admins. There is no command and no API for it.

use engine_db::{Db, Timestamp, Tx};
use serde::Serialize;
use serde_json::{Map, Value as Json};

use crate::{Action, Actor, Event, sql};

/// What a hold names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A form and all its submissions, also those still to come.
    Form(String),
    /// A submission of the form.
    Submission(String, i64),
    /// An item of the content type.
    Item(String, i64),
}

impl Target {
    /// From a form's or a row's parts; `None` if they do not fit together.
    pub fn from_parts(kind: &str, ty: &str, id: Option<i64>) -> Option<Target> {
        let ty = ty.to_string();
        match (kind, id) {
            ("form", None) => Some(Target::Form(ty)),
            ("submission", Some(id)) => Some(Target::Submission(ty, id)),
            ("item", Some(id)) => Some(Target::Item(ty, id)),
            _ => None,
        }
    }

    fn parts(&self) -> (&'static str, &str, Option<i64>) {
        match self {
            Target::Form(f) => ("form", f, None),
            Target::Submission(f, id) => ("submission", f, Some(*id)),
            Target::Item(t, id) => ("item", t, Some(*id)),
        }
    }
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.parts() {
            (kind, ty, Some(id)) => write!(f, "{kind} {ty} #{id}"),
            (kind, ty, None) => write!(f, "{kind} {ty}"),
        }
    }
}

/// A hold, standing or lifted.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Hold {
    pub id: i64,
    pub name: String,
    pub reason: String,
    /// `form`, `submission` or `item`.
    pub kind: String,
    /// The form's name or the content type.
    pub target_type: String,
    pub target_id: Option<i64>,
    pub set_by: String,
    pub set_at: String,
    pub lifted_by: Option<String>,
    pub lifted_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: i64,
    name: String,
    reason: String,
    kind: String,
    target_type: String,
    target_id: Option<i64>,
    set_by: String,
    set_at: Timestamp,
    lifted_by: Option<String>,
    lifted_at: Option<Timestamp>,
}

impl From<Row> for Hold {
    fn from(r: Row) -> Hold {
        Hold {
            id: r.id,
            name: r.name,
            reason: r.reason,
            kind: r.kind,
            target_type: r.target_type,
            target_id: r.target_id,
            set_by: r.set_by,
            set_at: r.set_at.iso(),
            lifted_by: r.lifted_by,
            lifted_at: r.lifted_at.map(|t| t.iso()),
        }
    }
}

/// Setting a hold failed.
#[derive(Debug, thiserror::Error)]
pub enum HoldError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("a hold with this name already stands there")]
    Exists,
    /// There is no such form, submission or item (any more).
    #[error("there is nothing with this name or number to hold")]
    NoTarget,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for HoldError {
    fn from(e: sqlx::Error) -> Self {
        HoldError::Other(e.into())
    }
}

/// The hold's row in the audit log: its name and target, not its reason
/// (that stays with the hold, which only admins read).
async fn audit(tx: &mut Tx, h: &Hold, action: Action, actor: &Actor) -> anyhow::Result<()> {
    let target = Target::from_parts(&h.kind, &h.target_type, h.target_id);
    let target = target.map(|t| t.to_string()).unwrap_or_default();
    let ev = Event {
        id: crate::random_hex(16),
        source: "legal",
        object_type: "legal_hold".into(),
        object_id: h.id.to_string(),
        action,
        actor: actor.clone(),
        before: None,
        after: Some(Map::from_iter([
            ("hold".to_string(), Json::from(h.name.as_str())),
            ("target".to_string(), Json::from(target.as_str())),
        ])),
        note: Some(match action {
            Action::Create => format!("legal hold set on {target}"),
            _ => format!("legal hold lifted from {target}"),
        }),
        locale: None,
        group: None,
        sensitive: Vec::new(),
    };
    crate::audit::write(tx, &ev).await
}

/// Set a hold in `tx`. The target's deletes wait from here until `tx` ends:
/// the caller checks **now**, in `tx`, that the target exists, and drops
/// `tx` with [`HoldError::NoTarget`] if not.
pub async fn set(
    tx: &mut Tx,
    target: &Target,
    name: &str,
    reason: &str,
    actor: &Actor,
) -> Result<Hold, HoldError> {
    let (name, reason) = (name.trim(), reason.trim());
    if name.is_empty() || name.chars().count() > 100 {
        return Err(HoldError::Invalid(
            "give the hold a name (at most 100 characters)",
        ));
    }
    if reason.is_empty() || reason.chars().count() > 2000 {
        return Err(HoldError::Invalid(
            "give the hold a reason (at most 2000 characters)",
        ));
    }
    let (kind, ty, id) = target.parts();
    let row: Option<Row> = sql::SET_HOLD
        .bind(name)
        .bind(reason)
        .bind(kind)
        .bind(ty)
        .bind(id)
        .bind(actor.author())
        .fetch_optional(&mut *tx)
        .await?;
    let h: Hold = row.ok_or(HoldError::Exists)?.into();
    audit(tx, &h, Action::Create, actor).await?;
    Ok(h)
}

/// Lift hold `id`. `None` if it does not stand (any more).
pub async fn lift(db: &Db, id: i64, actor: &Actor) -> anyhow::Result<Option<Hold>> {
    let mut tx = db.begin().await?;
    let row: Option<Row> = sql::LIFT_HOLD
        .bind(id)
        .bind(actor.author())
        .fetch_optional(&mut tx)
        .await?;
    let Some(h) = row.map(Hold::from) else {
        return Ok(None);
    };
    audit(&mut tx, &h, Action::Update, actor).await?;
    tx.commit().await?;
    Ok(Some(h))
}

/// The standing holds, oldest first.
pub async fn standing(db: &Db) -> anyhow::Result<Vec<Hold>> {
    let rows: Vec<Row> = sql::STANDING_HOLDS.q().fetch_all(db).await?;
    Ok(rows.into_iter().map(Hold::from).collect())
}

/// The last `limit` holds that were lifted, newest first.
pub async fn lifted(db: &Db, limit: i64) -> anyhow::Result<Vec<Hold>> {
    let rows: Vec<Row> = sql::LIFTED_HOLDS.bind(limit).fetch_all(db).await?;
    Ok(rows.into_iter().map(Hold::from).collect())
}

/// The standing holds that keep `target`: for a submission also its
/// form's.
pub async fn on(db: &Db, target: &Target) -> anyhow::Result<Vec<Hold>> {
    let (kind, ty, id) = target.parts();
    let rows: Vec<Row> = sql::HOLDS_ON
        .bind(kind)
        .bind(ty)
        .bind(id)
        .fetch_all(db)
        .await?;
    Ok(rows.into_iter().map(Hold::from).collect())
}

pub use engine_db::hold_refusal as refusal;

/// [`refusal`] anywhere in the chain of `e`.
pub fn refusal_any(e: &anyhow::Error) -> Option<String> {
    e.chain()
        .find_map(|c| c.downcast_ref::<sqlx::Error>().and_then(refusal))
}
