//! The redirects manager (the contrib set; DECISIONS.md, "Contrib set and
//! SEO"): redirects kept in the site's database, edited in the admin,
//! imported and exported as CSV, and written into the published output
//! ([`engine_core::redirects`]), where the file server answers them from
//! memory.
//!
//! Every way in checks the same things: the source is a path of this site
//! that is not the engine's own, the target is a path here or an
//! `http(s)` address (never `javascript:` or `//host`), the status is 301,
//! 302 or 410, and the new redirect makes no loop or chain longer than
//! [`engine_core::redirects::MAX_HOPS`]. Saves take a transaction-scoped
//! advisory lock, so two saves cannot each make half of a loop. Each change
//! is in the audit log (`source` `redirect`).
//!
//! When a published item's slug changes, [`slug_sink`] adds the redirect
//! from its old address to its new one in the save's own transaction.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use engine_core::redirects::{self as core, Redirect};
use engine_db::{Db, Timestamp, Tx};
use engine_lifecycle::{Action, Actor, Event, FieldErrors};
use serde::Serialize;
use serde_json::{Map, Value as Json, json};

use crate::sql;

/// The pseudo type of the change log rows the redirects table writes.
pub const CHANGE_KIND: &str = "_redirects";

/// One stored redirect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub id: i64,
    pub from: String,
    pub to: String,
    pub status: u16,
    pub note: String,
    /// Added by the engine when an item's slug changed.
    pub auto: bool,
    pub version: i32,
    pub updated_at: String,
}

#[derive(sqlx::FromRow)]
struct DbRow {
    id: i64,
    from_path: String,
    to_url: String,
    status: i16,
    note: String,
    auto: bool,
    version: i32,
    updated_at: Timestamp,
}

impl From<DbRow> for Row {
    fn from(r: DbRow) -> Row {
        Row {
            id: r.id,
            from: r.from_path,
            to: r.to_url,
            status: r.status as u16,
            note: r.note,
            auto: r.auto,
            version: r.version,
            updated_at: r.updated_at.iso(),
        }
    }
}

/// What a form, an import row or a command gives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Input {
    pub from: String,
    pub to: String,
    pub status: String,
    pub note: String,
}

/// A checked input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    pub from: String,
    pub to: String,
    pub status: u16,
    pub note: String,
}

impl Input {
    /// The input checked on its own (not yet against the other redirects).
    pub fn check(&self) -> Result<Checked, FieldErrors> {
        let mut e = FieldErrors::default();
        let from = core::check_from(&self.from)
            .map_err(|m| e.push("from", m))
            .ok();
        let status = match self.status.trim() {
            "" => Ok(301),
            s => s
                .parse::<u16>()
                .map_err(|_| "must be 301, 302 or 410".to_string())
                .and_then(core::check_status),
        };
        let status = status.map_err(|m| e.push("status", m)).ok();
        let to = match status {
            Some(410) => {
                if !self.to.trim().is_empty() {
                    e.push(
                        "to",
                        "must be empty for 410 Gone (the page is gone, not moved)",
                    );
                }
                Some(String::new())
            }
            _ => core::check_to(&self.to).map_err(|m| e.push("to", m)).ok(),
        };
        let note: String = self.note.trim().chars().take(500).collect();
        if let (Some(from), Some(to)) = (&from, &to)
            && from == to
        {
            e.push("to", "is the same as the source: it would loop");
        }
        match (from, to, status) {
            (Some(from), Some(to), Some(status)) if e.is_empty() => Ok(Checked {
                from,
                to,
                status,
                note,
            }),
            _ => Err(e),
        }
    }
}

/// Why a save failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Invalid(FieldErrors),
    #[error("this redirect was changed by someone else (now version {current})")]
    Conflict { current: i32 },
    #[error("no such redirect")]
    NotFound,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Error::Other(e.into())
    }
}

fn invalid(field: &str, msg: impl Into<String>) -> Error {
    let mut e = FieldErrors::default();
    e.push(field, msg);
    Error::Invalid(e)
}

/// The redirects of a site.
#[derive(Clone)]
pub struct Redirects {
    db: Db,
}

/// What an import did with one row.
#[derive(Debug, Clone, Serialize)]
pub struct RowResult {
    /// The CSV line (the header is line 1).
    pub line: usize,
    pub from: String,
    /// `created`, `updated`, `unchanged`, `would create`, `would update`
    /// or `failed`.
    pub outcome: String,
    pub errors: Vec<(String, String)>,
}

async fn lock(tx: &mut Tx) -> anyhow::Result<()> {
    sql::LOCK_REDIRECTS.q().execute(&mut *tx).await?;
    Ok(())
}

async fn all_in(tx: &mut Tx) -> anyhow::Result<HashMap<String, String>> {
    let rows: Vec<(String, String)> = sql::REDIRECT_PAIRS.q().fetch_all(&mut *tx).await?;
    Ok(rows.into_iter().collect())
}

fn audit_event(
    action: Action,
    actor: &Actor,
    from: &str,
    before: Option<&Checked>,
    after: Option<&Checked>,
) -> Event {
    let map = |c: &Checked| -> Map<String, Json> {
        let mut m = Map::new();
        m.insert("from".into(), c.from.clone().into());
        m.insert("to".into(), c.to.clone().into());
        m.insert("status".into(), c.status.into());
        m.insert("note".into(), c.note.clone().into());
        m
    };
    Event {
        id: engine_lifecycle::random_hex(8),
        source: "redirect",
        object_type: "redirect".into(),
        object_id: from.to_string(),
        action,
        actor: actor.clone(),
        before: before.map(map),
        after: after.map(map),
        note: None,
        locale: None,
        group: None,
        sensitive: Vec::new(),
    }
}

impl Redirects {
    pub fn new(db: Db) -> Redirects {
        Redirects { db }
    }

    /// Redirects whose source or target contains `search`, newest change
    /// first, and how many there are.
    pub async fn list(
        &self,
        search: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<(Vec<Row>, i64)> {
        let like = search.map(str::trim).filter(|s| !s.is_empty()).map(|s| {
            format!(
                "%{}%",
                s.to_lowercase()
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            )
        });
        let total: i64 = sql::COUNT_REDIRECTS
            .bind(like.clone())
            .scalar(&self.db)
            .await?;
        let rows: Vec<DbRow> = sql::LIST_REDIRECTS
            .bind(like)
            .bind(limit.clamp(1, 1000))
            .bind(offset.max(0))
            .fetch_all(&self.db)
            .await?;
        Ok((rows.into_iter().map(Row::from).collect(), total))
    }

    /// Every redirect, by source.
    pub async fn all(&self) -> anyhow::Result<Vec<Row>> {
        let rows: Vec<DbRow> = sql::ALL_REDIRECTS.q().fetch_all(&self.db).await?;
        Ok(rows.into_iter().map(Row::from).collect())
    }

    /// Whether a visitor to `path` (either spelling of a trailing slash)
    /// is sent on to another address. `410 Gone` sends nobody anywhere.
    pub async fn leads_on(&self, path: &str) -> anyhow::Result<bool> {
        Ok(sql::REDIRECT_LEADS_ON
            .bind(core::twins(path).to_vec())
            .scalar(&self.db)
            .await?)
    }

    pub async fn get(&self, id: i64) -> anyhow::Result<Option<Row>> {
        let r: Option<DbRow> = sql::GET_REDIRECT.bind(id).fetch_optional(&self.db).await?;
        Ok(r.map(Row::from))
    }

    /// Create (`id` `None`) or change a redirect the caller read at
    /// `expected` (its version).
    pub async fn save(
        &self,
        id: Option<i64>,
        expected: Option<i32>,
        input: &Input,
        actor: &Actor,
    ) -> Result<Row, Error> {
        let c = input.check().map_err(Error::Invalid)?;
        let mut tx = self.db.begin().await?;
        lock(&mut tx).await?;
        let row = save_in(&mut tx, id, expected, &c, actor).await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Delete a redirect the caller read at `expected`.
    pub async fn delete(&self, id: i64, expected: i32, actor: &Actor) -> Result<(), Error> {
        let mut tx = self.db.begin().await?;
        let Some(old) = sql::LOCK_REDIRECT
            .bind(id)
            .fetch_optional::<DbRow>(&mut tx)
            .await?
        else {
            return Err(Error::NotFound);
        };
        if old.version != expected {
            return Err(Error::Conflict {
                current: old.version,
            });
        }
        sql::DELETE_REDIRECT.bind(id).execute(&mut tx).await?;
        let before = Checked {
            from: old.from_path.clone(),
            to: old.to_url,
            status: old.status as u16,
            note: old.note,
        };
        engine_lifecycle::audit::write(
            &mut tx,
            &audit_event(Action::Delete, actor, &old.from_path, Some(&before), None),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Import rows (`(line, input)`): each checked, then saved (a source
    /// that exists is updated), unless `dry_run`. One row's failure does
    /// not stop the others; every save is audited with `actor`'s batch.
    /// A dry run checks against the redirects as they would be after the
    /// rows before it.
    pub async fn import(
        &self,
        rows: &[(usize, Input)],
        dry_run: bool,
        actor: &Actor,
    ) -> anyhow::Result<Vec<RowResult>> {
        let mut out = Vec::with_capacity(rows.len());
        let mut tx = self.db.begin().await?;
        lock(&mut tx).await?;
        let mut pairs = all_in(&mut tx).await?;
        for (line, input) in rows {
            let mut r = RowResult {
                line: *line,
                from: input.from.trim().to_string(),
                outcome: String::new(),
                errors: Vec::new(),
            };
            let c = match input.check() {
                Ok(c) => c,
                Err(e) => {
                    r.outcome = "failed".into();
                    r.errors = e.0;
                    out.push(r);
                    continue;
                }
            };
            let exists = pairs.contains_key(&c.from);
            let mut others = pairs.clone();
            others.remove(&c.from);
            if let Some(chain) = core::find_loop(&others, &c.from, &c.to) {
                r.outcome = "failed".into();
                r.errors = vec![("to".into(), loop_message(&chain))];
                out.push(r);
                continue;
            }
            if dry_run {
                r.outcome = if exists {
                    "would update"
                } else {
                    "would create"
                }
                .into();
                pairs.insert(c.from.clone(), c.to.clone());
                out.push(r);
                continue;
            }
            // Each row in a savepoint: a row the database refuses leaves
            // the others.
            sql::SAVEPOINT.q().execute(&mut tx).await?;
            let id = sql::REDIRECT_ID_OF
                .bind(c.from.as_str())
                .scalar_opt::<i64>(&mut tx)
                .await?;
            match save_in(&mut tx, id, None, &c, actor).await {
                Ok(_) => {
                    sql::RELEASE_SAVEPOINT.q().execute(&mut tx).await?;
                    pairs.insert(c.from.clone(), c.to.clone());
                    r.outcome = if exists { "updated" } else { "created" }.into();
                }
                Err(e) => {
                    sql::ROLLBACK_SAVEPOINT.q().execute(&mut tx).await?;
                    r.outcome = "failed".into();
                    r.errors = match e {
                        Error::Invalid(f) => f.0,
                        other => vec![("_".into(), other.to_string())],
                    };
                }
            }
            out.push(r);
        }
        if dry_run {
            // Dropped, not committed: rolled back.
            drop(tx);
        } else {
            tx.commit().await?;
        }
        Ok(out)
    }

    /// Write the redirects into the output folder `dir`
    /// ([`engine_core::redirects::FILE`]). `true` when the file changed.
    pub async fn write_file(&self, dir: &Path) -> anyhow::Result<bool> {
        let list: Vec<Redirect> = self
            .all()
            .await?
            .into_iter()
            .map(|r| Redirect {
                from: r.from,
                to: r.to,
                status: r.status,
            })
            .collect();
        Ok(core::write(dir, &list)?)
    }
}

fn loop_message(chain: &[String]) -> String {
    if chain.len() > core::MAX_HOPS + 1 {
        format!(
            "makes a chain of more than {} redirects: {} …",
            core::MAX_HOPS,
            chain[..core::MAX_HOPS + 1].join(" → ")
        )
    } else {
        format!("makes a loop: {}", chain.join(" → "))
    }
}

async fn save_in(
    tx: &mut Tx,
    id: Option<i64>,
    expected: Option<i32>,
    c: &Checked,
    actor: &Actor,
) -> Result<Row, Error> {
    let mut pairs = all_in(tx).await?;
    let before = match id {
        Some(id) => {
            let Some(old) = sql::LOCK_REDIRECT
                .bind(id)
                .fetch_optional::<DbRow>(&mut *tx)
                .await?
            else {
                return Err(Error::NotFound);
            };
            if let Some(v) = expected
                && old.version != v
            {
                return Err(Error::Conflict {
                    current: old.version,
                });
            }
            pairs.remove(&old.from_path);
            Some(Checked {
                from: old.from_path,
                to: old.to_url,
                status: old.status as u16,
                note: old.note,
            })
        }
        None => None,
    };
    if before.as_ref().is_none_or(|b| b.from != c.from) && pairs.contains_key(&c.from) {
        return Err(invalid("from", "already has a redirect"));
    }
    pairs.remove(&c.from);
    if let Some(chain) = core::find_loop(&pairs, &c.from, &c.to) {
        return Err(invalid("to", loop_message(&chain)));
    }
    let now = Timestamp::now();
    let row: DbRow = match id {
        Some(id) => {
            sql::UPDATE_REDIRECT
                .bind(id)
                .bind(c.from.as_str())
                .bind(c.to.as_str())
                .bind(c.status as i32)
                .bind(c.note.as_str())
                .bind(now)
                .fetch_one(&mut *tx)
                .await?
        }
        None => {
            sql::INSERT_REDIRECT
                .bind(c.from.as_str())
                .bind(c.to.as_str())
                .bind(c.status as i32)
                .bind(c.note.as_str())
                .bind(false)
                .bind(now)
                .fetch_one(&mut *tx)
                .await?
        }
    };
    let action = if before.is_some() {
        Action::Update
    } else {
        Action::Create
    };
    engine_lifecycle::audit::write(
        tx,
        &audit_event(action, actor, &c.from, before.as_ref(), Some(c)),
    )
    .await?;
    Ok(row.into())
}

/// A type's item route, as far as addresses go: its pattern and whether
/// it names items by `slug` or `id`.
#[derive(Debug, Clone)]
pub struct ItemRoute {
    pattern: String,
    by_slug: bool,
    /// On a multilingual site: the pattern in each language, with its
    /// prefix (DECISIONS.md, "Internationalisation").
    localised: BTreeMap<String, String>,
}

/// The item routes of a site's configuration, by type.
pub fn item_routes(cfg: &engine_core::SiteConfig) -> BTreeMap<String, ItemRoute> {
    let locales = engine_core::i18n::Locales::from_config(&cfg.site.language, &cfg.i18n)
        .ok()
        .filter(|l| l.is_multilingual());
    cfg.routes
        .iter()
        .filter_map(|r| {
            let t = r.content_type.clone()?;
            let pattern = engine_core::routes::normalize_path(&r.path);
            let by_slug = pattern.contains("{slug}");
            let localised = match &locales {
                Some(ls) => ls
                    .list()
                    .iter()
                    .map(|l| {
                        (
                            l.tag.to_string(),
                            engine_core::routes::localised_path(r, ls, l),
                        )
                    })
                    .collect(),
                None => BTreeMap::new(),
            };
            Some((
                t,
                ItemRoute {
                    pattern,
                    by_slug,
                    localised,
                },
            ))
        })
        .collect()
}

/// The addresses of a published item: its own language's for a
/// translatable item (its record names its `locale`), each language's for
/// any other item on a multilingual site, else the one.
fn paths_of(r: &ItemRoute, row: &Map<String, Json>) -> Vec<String> {
    if row.get("status").and_then(Json::as_str) != Some("published") {
        return Vec::new();
    }
    let Some(slug) = row.get("slug").and_then(Json::as_str) else {
        return Vec::new();
    };
    if r.localised.is_empty() {
        return vec![r.pattern.replace("{slug}", slug)];
    }
    match row.get("locale").and_then(Json::as_str) {
        Some(l) => r
            .localised
            .get(l)
            .map(|p| p.replace("{slug}", slug))
            .into_iter()
            .collect(),
        None => r
            .localised
            .values()
            .map(|p| p.replace("{slug}", slug))
            .collect(),
    }
}

/// The sink that keeps old addresses working: when a published item's
/// slug changes, a `301` from its old address to its new one is added in
/// the save's transaction (and redirects that led to the old address now
/// lead to the new one, so no chain grows). Whenever an item is published
/// at an address, a redirect from that address is removed: the page wins.
pub fn slug_sink(routes: BTreeMap<String, ItemRoute>) -> engine_lifecycle::SinkFn {
    let routes = std::sync::Arc::new(routes);
    std::sync::Arc::new(move |tx: &mut Tx, ev: &Event| {
        let routes = routes.clone();
        Box::pin(async move {
            if ev.source != "content" {
                return Ok(());
            }
            let Some(r) = routes.get(&ev.object_type).filter(|r| r.by_slug) else {
                return Ok(());
            };
            let news = ev
                .after
                .as_ref()
                .map(|a| paths_of(r, a))
                .unwrap_or_default();
            let olds = ev
                .before
                .as_ref()
                .map(|b| paths_of(r, b))
                .unwrap_or_default();
            // Each language's old address to the same language's new one.
            for (i, new) in news.iter().enumerate() {
                redirect_one(tx, new.clone(), olds.get(i).cloned()).await?;
            }
            Ok(())
        })
    })
}

/// A published item now at `new`, maybe moved from `old`.
async fn redirect_one(tx: &mut Tx, new: String, old: Option<String>) -> anyhow::Result<()> {
    // A page now lives here: no redirect may hide it.
    let twin = new.trim_end_matches('/').to_string();
    sql::DELETE_REDIRECT_FROM
        .bind(vec![new.clone(), twin])
        .execute(&mut *tx)
        .await?;
    let Some(old) = old.filter(|o| *o != new) else {
        return Ok(());
    };
    lock(tx).await?;
    sql::REPOINT_REDIRECTS
        .bind(old.as_str())
        .bind(new.as_str())
        .bind(Timestamp::now())
        .execute(&mut *tx)
        .await?;
    sql::UPSERT_AUTO_REDIRECT
        .bind(old.as_str())
        .bind(new.as_str())
        .bind(Timestamp::now())
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// A redirect row as an import or export column set.
pub const CSV_COLUMNS: [&str; 4] = ["from", "to", "status", "note"];

/// The redirects as CSV (formula-safe, see [`crate::csv`]).
pub fn to_csv(rows: &[Row]) -> String {
    let mut out = crate::csv::Writer::new(&CSV_COLUMNS);
    for r in rows {
        out.row(&[
            r.from.as_str(),
            r.to.as_str(),
            &r.status.to_string(),
            r.note.as_str(),
        ]);
    }
    out.finish()
}

/// Rows of a redirects CSV (`from,to,status,note`; `to` and the rest
/// optional by header), with their line numbers.
pub fn from_csv(text: &str) -> Result<Vec<(usize, Input)>, String> {
    let table = crate::csv::parse(text, &crate::csv::Limits::for_machine())?;
    let col = |name: &str| table.header.iter().position(|h| h == name);
    let from = col("from").ok_or("the first line must name the columns, with `from`")?;
    let (to, status, note) = (col("to"), col("status"), col("note"));
    if let Some(unknown) = table
        .header
        .iter()
        .find(|h| !CSV_COLUMNS.contains(&h.as_str()))
    {
        return Err(format!(
            "unknown column `{unknown}` (use {})",
            CSV_COLUMNS.join(", ")
        ));
    }
    let get = |row: &[String], i: Option<usize>| -> String {
        i.and_then(|i| row.get(i)).cloned().unwrap_or_default()
    };
    Ok(table
        .rows
        .iter()
        .map(|(line, row)| {
            (
                *line,
                Input {
                    from: get(row, Some(from)),
                    to: get(row, to),
                    status: get(row, status),
                    note: get(row, note),
                },
            )
        })
        .collect())
}

/// For an admin's JSON or messages: a row's fields.
pub fn row_json(r: &Row) -> Json {
    json!({ "from": r.from, "to": r.to, "status": r.status, "note": r.note })
}
