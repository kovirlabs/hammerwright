//! The audit log: who did what to which object, when, with the fields that
//! changed. Rows are written in the transaction of the change ([`write`]),
//! so a change and its record commit or vanish together; the table refuses
//! updates and deletes (a trigger) except the retention prune ([`prune`]).

use engine_db::{Db, Timestamp, Tx};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::{Event, sql};

/// Longest value kept per field, in characters (a long Markdown body is
/// kept by its revision; the log keeps the start).
pub const MAX_VALUE_CHARS: usize = 2000;

/// What replaces a secret's value.
pub const REDACTED: &str = "[redacted]";

/// Field names that are secrets wherever they appear.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "private_key",
    "credential",
    "otp",
    "totp",
];

/// Whether `field` is a secret: declared `sensitive`, or named like one
/// (`password`, `password_hash`, `api_token`...).
pub fn is_secret(field: &str, sensitive: &[String]) -> bool {
    let f = field.to_ascii_lowercase();
    sensitive.iter().any(|s| s == field)
        || SECRET_WORDS.iter().any(|w| {
            f == *w
                || f.starts_with(&format!("{w}_"))
                || f.ends_with(&format!("_{w}"))
                || f.contains(&format!("_{w}_"))
        })
}

/// `row` with secrets replaced by [`REDACTED`] and long values cut.
pub fn redacted(row: &Map<String, Json>, sensitive: &[String]) -> Map<String, Json> {
    row.iter()
        .map(|(k, v)| {
            let v = if is_secret(k, sensitive) {
                Json::String(REDACTED.into())
            } else {
                v.clone()
            };
            (k.clone(), v)
        })
        .collect()
}

fn kept(field: &str, v: &Json, sensitive: &[String]) -> Json {
    if is_secret(field, sensitive) {
        return Json::String(REDACTED.into());
    }
    match v {
        Json::String(s) if s.chars().count() > MAX_VALUE_CHARS => {
            let cut: String = s.chars().take(MAX_VALUE_CHARS).collect();
            Json::String(format!("{cut}…"))
        }
        Json::Array(_) | Json::Object(_) => {
            let text = v.to_string();
            if text.len() > MAX_VALUE_CHARS * 4 {
                json!({ "truncated": true, "bytes": text.len() })
            } else {
                v.clone()
            }
        }
        _ => v.clone(),
    }
}

/// The fields that differ between `before` and `after`:
/// `{"field": {"from": .., "to": ..}}` (`from` missing when creating, `to`
/// when deleting), secrets redacted (the change is recorded, not the value).
pub fn diff(
    before: Option<&Map<String, Json>>,
    after: Option<&Map<String, Json>>,
    sensitive: &[String],
) -> Map<String, Json> {
    let empty = Map::new();
    let (b, a) = (before.unwrap_or(&empty), after.unwrap_or(&empty));
    let mut keys: Vec<&String> = b.keys().chain(a.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut out = Map::new();
    for k in keys {
        let (x, y) = (b.get(k), a.get(k));
        let same = match (x, y) {
            (Some(x), Some(y)) => x == y,
            (None, Some(Json::Null)) | (Some(Json::Null), None) => true,
            _ => false,
        };
        if same {
            continue;
        }
        let mut entry = Map::new();
        if before.is_some() {
            entry.insert("from".into(), kept(k, x.unwrap_or(&Json::Null), sensitive));
        }
        if after.is_some() {
            entry.insert("to".into(), kept(k, y.unwrap_or(&Json::Null), sensitive));
        }
        out.insert(k.clone(), Json::Object(entry));
    }
    out
}

/// Record `ev` in the log, in the change's transaction.
pub async fn write(tx: &mut Tx, ev: &Event) -> anyhow::Result<()> {
    sql::INSERT_AUDIT
        .bind(ev.actor.kind.as_str())
        .bind(ev.actor.name.as_deref())
        .bind(ev.actor.request_id.as_deref())
        .bind(ev.action.as_str())
        .bind(ev.source)
        .bind(ev.object_type.as_str())
        .bind(ev.object_id.as_str())
        .bind(Json::Object(ev.changes()))
        .bind(ev.note.as_deref())
        .bind(ev.actor.batch.as_deref())
        .bind(ev.locale.as_deref())
        .bind(ev.group.as_deref())
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Record an operator's lever (the control room, `engine control`,
/// break-glass) in a transaction of its own: `source` `control`. `at`:
/// when it happened, for entries replayed from the host's local log
/// after the database was unavailable (else now).
#[allow(clippy::too_many_arguments)]
pub async fn record_operator(
    db: &Db,
    actor: &crate::Actor,
    action: &str,
    object_type: &str,
    object_id: &str,
    changes: Map<String, Json>,
    note: Option<&str>,
    at: Option<engine_db::Timestamp>,
) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    let note = note.map(|n| n.chars().take(MAX_VALUE_CHARS).collect::<String>());
    match at {
        Some(at) => {
            sql::INSERT_AUDIT_AT
                .bind(actor.kind.as_str())
                .bind(actor.name.as_deref())
                .bind(actor.request_id.as_deref())
                .bind(action)
                .bind("control")
                .bind(object_type)
                .bind(object_id)
                .bind(Json::Object(changes))
                .bind(note)
                .bind(at)
                .execute(&mut tx)
                .await?;
        }
        None => {
            write_operator(
                &mut tx,
                actor,
                action,
                object_type,
                object_id,
                changes,
                note.as_deref(),
            )
            .await?;
        }
    };
    tx.commit().await?;
    Ok(())
}

/// An operator's lever pulled in the users database, on its way to the log
/// in the site's: made ([`Queued::operator`]) and stored in the change's own
/// transaction, then written here once ([`Queued::write_once`]). The
/// outbox is `engine_auth::outbox`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queued {
    actor_kind: String,
    actor: Option<String>,
    request_id: Option<String>,
    batch: Option<String>,
    action: String,
    object_type: String,
    object_id: String,
    changes: Map<String, Json>,
    note: Option<String>,
}

impl Queued {
    /// What [`write_operator`] would record.
    pub fn operator(
        actor: &crate::Actor,
        action: &str,
        object_type: &str,
        object_id: &str,
        changes: Map<String, Json>,
        note: Option<&str>,
    ) -> Queued {
        Queued {
            actor_kind: actor.kind.as_str().into(),
            actor: actor.name.clone(),
            request_id: actor.request_id.clone(),
            batch: actor.batch.clone(),
            action: action.into(),
            object_type: object_type.into(),
            object_id: object_id.into(),
            changes,
            note: note.map(|n| n.chars().take(MAX_VALUE_CHARS).collect()),
        }
    }

    /// Write it to the log as of `at`, unless the row `key` (a UUID) is
    /// there already. Whether it was written now.
    pub async fn write_once(self, db: &Db, key: &str, at: Timestamp) -> anyhow::Result<bool> {
        let n = sql::INSERT_AUDIT_ONCE
            .bind(self.actor_kind)
            .bind(self.actor)
            .bind(self.request_id)
            .bind(self.action)
            .bind("control")
            .bind(self.object_type)
            .bind(self.object_id)
            .bind(Json::Object(self.changes))
            .bind(self.note)
            .bind(self.batch)
            .bind(at)
            .bind(key)
            .execute(db)
            .await?;
        Ok(n > 0)
    }
}

/// [`record_operator`] (now) in the caller's transaction, with the change
/// it records: `source` `control`.
pub async fn write_operator(
    tx: &mut Tx,
    actor: &crate::Actor,
    action: &str,
    object_type: &str,
    object_id: &str,
    changes: Map<String, Json>,
    note: Option<&str>,
) -> anyhow::Result<()> {
    let note = note.map(|n| n.chars().take(MAX_VALUE_CHARS).collect::<String>());
    sql::INSERT_AUDIT
        .bind(actor.kind.as_str())
        .bind(actor.name.as_deref())
        .bind(actor.request_id.as_deref())
        .bind(action)
        .bind("control")
        .bind(object_type)
        .bind(object_id)
        .bind(Json::Object(changes))
        .bind(note)
        .bind(actor.batch.as_deref())
        // No language or translation group: an operator's lever.
        .bind(None::<String>)
        .bind(None::<String>)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Record something the engine itself did (a compartment's state change)
/// in a transaction of its own: `source` `engine`, actor `system` with
/// `what` as its name, `changes` as given (no secrets: the caller's).
pub async fn record_engine(
    db: &Db,
    what: &str,
    action: &str,
    object_type: &str,
    object_id: &str,
    changes: Map<String, Json>,
    note: Option<&str>,
) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    write_engine(&mut tx, what, action, object_type, object_id, changes, note).await?;
    tx.commit().await?;
    Ok(())
}

/// [`record_engine`] in the caller's transaction.
pub(crate) async fn write_engine(
    tx: &mut Tx,
    what: &str,
    action: &str,
    object_type: &str,
    object_id: &str,
    changes: Map<String, Json>,
    note: Option<&str>,
) -> anyhow::Result<()> {
    let actor = crate::Actor::system(what);
    sql::INSERT_AUDIT
        .bind(actor.kind.as_str())
        .bind(actor.name.as_deref())
        .bind(None::<String>)
        .bind(action)
        .bind("engine")
        .bind(object_type)
        .bind(object_id)
        .bind(Json::Object(changes))
        .bind(note.map(|n| n.chars().take(MAX_VALUE_CHARS).collect::<String>()))
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(None::<String>)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// One row of the log.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub id: i64,
    pub at: String,
    pub actor_kind: String,
    pub actor: Option<String>,
    pub request_id: Option<String>,
    pub action: String,
    pub source: String,
    pub object_type: String,
    pub object_id: String,
    pub changes: Json,
    pub note: Option<String>,
    /// The bulk action or import this change was one of: every item of
    /// one batch shares it.
    pub batch: Option<String>,
}

#[derive(sqlx::FromRow)]
struct EntryRow {
    id: i64,
    at: Timestamp,
    actor_kind: String,
    actor: Option<String>,
    request_id: Option<String>,
    action: String,
    source: String,
    object_type: String,
    object_id: String,
    changes: sqlx::types::Json<Json>,
    note: Option<String>,
    batch: Option<String>,
}

/// What to show of the log; empty filters match everything.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Filter {
    /// `admin`, `api`, `console`...
    #[serde(default)]
    pub actor_kind: Option<String>,
    /// Part of the actor's name (an email), ignoring case.
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub object_type: Option<String>,
    #[serde(default)]
    pub object_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    /// From this day (`YYYY-MM-DD`, UTC), inclusive.
    #[serde(default)]
    pub since: Option<String>,
    /// Up to this day, inclusive.
    #[serde(default)]
    pub until: Option<String>,
    /// One bulk action or import.
    #[serde(default)]
    pub batch: Option<String>,
}

impl Filter {
    fn clean(v: &Option<String>) -> Option<String> {
        v.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn day(v: &Option<String>) -> anyhow::Result<Option<String>> {
        match Self::clean(v) {
            None => Ok(None),
            Some(d) if is_day(&d) => Ok(Some(d)),
            Some(d) => anyhow::bail!("`{d}` is not a date (YYYY-MM-DD)"),
        }
    }

    /// `q` with this filter as its first nine arguments.
    pub(crate) fn bind(
        &self,
        q: &'static engine_db::Sql,
    ) -> anyhow::Result<engine_db::Query<'static>> {
        let like = Self::clean(&self.actor).map(|a| {
            format!(
                "%{}%",
                a.to_lowercase()
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            )
        });
        Ok(q.bind(Self::clean(&self.actor_kind))
            .bind(like)
            .bind(Self::clean(&self.action))
            .bind(Self::clean(&self.object_type))
            .bind(Self::clean(&self.object_id))
            .bind(Self::clean(&self.request_id))
            .bind(Self::day(&self.since)?)
            .bind(Self::day(&self.until)?)
            .bind(Self::clean(&self.batch)))
    }
}

fn is_day(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// The newest entries matching `f`, `limit` from `offset`, and how many
/// match in all. A bad date is an error.
pub async fn list(
    db: &Db,
    f: &Filter,
    limit: i64,
    offset: i64,
) -> anyhow::Result<(Vec<Entry>, i64)> {
    let total: i64 = f.bind(&sql::COUNT_AUDIT)?.scalar(db).await?;
    let rows: Vec<EntryRow> = f
        .bind(&sql::LIST_AUDIT)?
        .bind(limit.clamp(1, 500))
        .bind(offset.max(0))
        .fetch_all(db)
        .await?;
    Ok((
        rows.into_iter()
            .map(|r| Entry {
                id: r.id,
                at: r.at.iso(),
                actor_kind: r.actor_kind,
                actor: r.actor,
                request_id: r.request_id,
                action: r.action,
                source: r.source,
                object_type: r.object_type,
                object_id: r.object_id,
                changes: r.changes.0,
                note: r.note,
                batch: r.batch,
            })
            .collect(),
        total,
    ))
}

/// `[audit]` in site.toml.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditConfig {
    /// Entries older than this many days are removed by the hourly cleanup
    /// job (with `jobs`) or `engine audit prune`; 0 keeps them forever.
    #[serde(default = "default_retention")]
    pub retention_days: u32,
    /// `[audit.export]`: the push to a collector ([`crate::export`]).
    #[serde(default)]
    pub export: Option<crate::export::ExportConfig>,
}

fn default_retention() -> u32 {
    365
}

impl Default for AuditConfig {
    fn default() -> Self {
        AuditConfig {
            retention_days: default_retention(),
            export: None,
        }
    }
}

impl AuditConfig {
    pub fn from_site(t: Option<&toml::Table>) -> anyhow::Result<AuditConfig> {
        match t {
            None => Ok(AuditConfig::default()),
            Some(t) => {
                let c: AuditConfig = t
                    .clone()
                    .try_into()
                    .map_err(|e| anyhow::anyhow!("[audit] {e}"))?;
                if let Some(e) = &c.export {
                    e.check()?;
                }
                Ok(c)
            }
        }
    }
}

/// Let this transaction delete from the log (the trigger's one exception).
pub(crate) async fn allow_prune(tx: &mut Tx) -> anyhow::Result<()> {
    engine_db::query("SET LOCAL engine.audit_prune = 'on'")
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Remove entries older than the retention (none when it is 0). With
/// `[audit.export]`, those not yet sent are held first
/// ([`crate::export`]).
pub async fn prune(db: &Db, cfg: &AuditConfig) -> anyhow::Result<crate::export::Pruned> {
    if cfg.retention_days == 0 {
        return Ok(Default::default());
    }
    if let Some(e) = &cfg.export {
        return crate::export::prune(db, cfg, e).await;
    }
    let mut tx = db.begin().await?;
    allow_prune(&mut tx).await?;
    let removed = sql::PRUNE_AUDIT
        .bind(cfg.retention_days as i64)
        .execute(&mut tx)
        .await?;
    tx.commit().await?;
    Ok(crate::export::Pruned { removed, gap: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_redacted_by_name_and_declaration() {
        for s in [
            "password",
            "password_hash",
            "api_token",
            "token",
            "x_secret_y",
            "totp",
        ] {
            assert!(is_secret(s, &[]), "{s}");
        }
        for s in ["title", "tokens_used", "passage", "notes", "secretary"] {
            assert!(!is_secret(s, &[]), "{s}");
        }
        assert!(is_secret("pin", &["pin".into()]));
        let before = json!({"title": "a", "password": "old", "n": 1, "gone": null})
            .as_object()
            .cloned()
            .unwrap();
        let after = json!({"title": "b", "password": "new", "n": 1})
            .as_object()
            .cloned()
            .unwrap();
        let d = diff(Some(&before), Some(&after), &[]);
        assert_eq!(
            Json::Object(d),
            json!({
                "title": {"from": "a", "to": "b"},
                "password": {"from": REDACTED, "to": REDACTED},
            })
        );
        let created = diff(None, Some(&after), &["n".into()]);
        assert_eq!(created["n"], json!({"to": REDACTED}));
        assert!(!created["title"].as_object().unwrap().contains_key("from"));
        let long = json!({"body": "x".repeat(MAX_VALUE_CHARS + 10)})
            .as_object()
            .cloned()
            .unwrap();
        let d = diff(None, Some(&long), &[]);
        assert_eq!(
            d["body"]["to"].as_str().unwrap().chars().count(),
            MAX_VALUE_CHARS + 1
        );
    }
}
