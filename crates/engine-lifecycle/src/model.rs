//! App models: the site crate's own tables saved through the lifecycle.
//!
//! A model names a table (with a `bigint` key, `id` by default) and the
//! rules of its fields; [`Models`] creates, updates and deletes rows of it
//! with the same steps as a content item: field rules, before hooks in the
//! transaction, cross-field checks, `unique`, the app's validators, the
//! audit row and the sinks (webhooks) in the transaction, after hooks after
//! the commit. Values are JSON; PostgreSQL turns them into the columns'
//! types (`jsonb_populate_record`), so the engine needs no decoder per
//! column type, and rows come back as JSON (`to_jsonb`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use engine_db::{Db, Tx, query};
use serde_json::{Map, Value as Json};

use crate::rules::{Check, FieldErrors, Rules};
use crate::{Action, Actor, Change, Event, HookError, Lifecycle, Record, audit, sql};

/// An app model (`App::model`).
#[derive(Debug, Clone)]
pub struct Model {
    pub name: String,
    pub table: String,
    /// The key column (`bigint`).
    pub key: String,
    pub fields: Vec<(String, Rules)>,
    pub checks: Vec<Check>,
}

/// A lowercase SQL identifier.
pub fn ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

impl Model {
    /// The model `name` stored in `table`, keyed by `id`.
    pub fn new(name: &str, table: &str) -> Model {
        Model {
            name: name.to_string(),
            table: table.to_string(),
            key: "id".into(),
            fields: Vec::new(),
            checks: Vec::new(),
        }
    }

    /// Another key column (a `bigint`).
    pub fn key(mut self, column: &str) -> Self {
        self.key = column.to_string();
        self
    }

    /// The rules of a column.
    pub fn field(mut self, column: &str, rules: Rules) -> Self {
        self.fields.push((column.to_string(), rules));
        self
    }

    /// A check across fields.
    pub fn check(mut self, c: Check) -> Self {
        self.checks.push(c);
        self
    }

    /// Columns declared `sensitive` (redacted in the log and webhooks).
    pub fn sensitive(&self) -> Vec<String> {
        self.fields
            .iter()
            .filter(|(_, r)| r.sensitive)
            .map(|(n, _)| n.clone())
            .collect()
    }

    /// Names are identifiers, checks well formed.
    pub fn well_formed(&self) -> Result<(), String> {
        let what = format!("model `{}`", self.name);
        if !ident(&self.name) {
            return Err(format!(
                "{what}: names are lowercase letters, digits and `_`"
            ));
        }
        for t in [&self.table, &self.key] {
            if !ident(t) {
                return Err(format!("{what}: `{t}` is not a plain lowercase SQL name"));
            }
        }
        for (f, _) in &self.fields {
            if !ident(f) {
                return Err(format!(
                    "{what}: field `{f}` is not a plain lowercase SQL name"
                ));
            }
        }
        for c in &self.checks {
            c.well_formed().map_err(|e| format!("{what}: {e}"))?;
        }
        Ok(())
    }

    fn rules(&self, field: &str) -> Option<&Rules> {
        self.fields.iter().find(|(f, _)| f == field).map(|(_, r)| r)
    }
}

/// Why a model save failed.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error(transparent)]
    Invalid(FieldErrors),
    #[error("no {model} #{id}")]
    NotFound { model: String, id: i64 },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for SaveError {
    fn from(e: sqlx::Error) -> Self {
        SaveError::Other(e.into())
    }
}

impl From<HookError> for SaveError {
    fn from(e: HookError) -> Self {
        match e {
            HookError::Invalid(f) => SaveError::Invalid(f),
            HookError::Failed(e) => SaveError::Other(e),
        }
    }
}

/// Columns per table, read once per process.
fn columns_cache() -> &'static Mutex<HashMap<String, Arc<Vec<String>>>> {
    static C: std::sync::OnceLock<Mutex<HashMap<String, Arc<Vec<String>>>>> =
        std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

/// The checks a save makes before it touches the database: every key a
/// column (the key itself never changed), and each column's rules.
fn precheck(m: &Model, cols: &[String], given: &Map<String, Json>, updating: bool) -> FieldErrors {
    let mut errs = FieldErrors::default();
    for k in given.keys() {
        if !cols.iter().any(|c| c == k) {
            errs.push(k, format!("is not a column of `{}`", m.table));
        } else if k == &m.key && updating {
            errs.push(k, "is the key; it cannot change");
        }
    }
    for (f, r) in &m.fields {
        match given.get(f) {
            Some(v) => {
                if let Err(e) = r.check(Some(v)) {
                    errs.push(f, e);
                }
            }
            None if !updating => {
                if let Err(e) = r.check(None) {
                    errs.push(f, e);
                }
            }
            None => {}
        }
    }
    errs
}

/// Saves rows of the app's models (see the module).
#[derive(Clone)]
pub struct Models {
    db: Db,
}

impl Models {
    pub fn new(db: Db) -> Models {
        Models { db }
    }

    fn model(&self, name: &str) -> Result<Arc<Model>, SaveError> {
        crate::of(&self.db)
            .find_model(name)
            .cloned()
            .ok_or_else(|| SaveError::Other(anyhow::anyhow!("no model `{name}` is registered")))
    }

    async fn columns(&self, m: &Model) -> Result<Arc<Vec<String>>, SaveError> {
        if let Some(c) = columns_cache().lock().unwrap().get(&m.table) {
            return Ok(c.clone());
        }
        let cols: Vec<String> = sql::COLUMNS.bind(&m.table).scalars(&self.db).await?;
        if cols.is_empty() {
            return Err(SaveError::Other(anyhow::anyhow!(
                "model `{}`: no table `{}` (is its migration applied?)",
                m.name,
                m.table
            )));
        }
        let cols = Arc::new(cols);
        columns_cache()
            .lock()
            .unwrap()
            .insert(m.table.clone(), cols.clone());
        Ok(cols)
    }

    /// The model's table columns, in order.
    pub async fn columns_of(&self, name: &str) -> Result<Vec<String>, SaveError> {
        let m = self.model(name)?;
        Ok(self.columns(&m).await?.as_ref().clone())
    }

    /// Rows `offset..offset+limit` by key, as JSON.
    pub async fn list(
        &self,
        name: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Map<String, Json>>, SaveError> {
        let m = self.model(name)?;
        let sql = format!(
            "SELECT to_jsonb(m) FROM {} m ORDER BY m.{} LIMIT $1 OFFSET $2",
            m.table, m.key
        );
        let rows: Vec<Json> = query(sql)
            .bind(limit.max(0))
            .bind(offset.max(0))
            .scalars(&self.db)
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| r.as_object().cloned())
            .collect())
    }

    /// The checks a save of `values` makes before the database (columns,
    /// each column's rules), without saving: an import's dry run.
    pub async fn check_values(
        &self,
        name: &str,
        values: &Map<String, Json>,
        updating: bool,
    ) -> Result<FieldErrors, SaveError> {
        let m = self.model(name)?;
        let cols = self.columns(&m).await?;
        Ok(precheck(&m, &cols, values, updating))
    }

    /// One row as JSON.
    pub async fn get(&self, name: &str, id: i64) -> Result<Option<Map<String, Json>>, SaveError> {
        let m = self.model(name)?;
        let sql = format!(
            "SELECT to_jsonb(m) FROM {} m WHERE m.{} = $1",
            m.table, m.key
        );
        let row: Option<Json> = query(sql).bind(id).scalar_opt(&self.db).await?;
        Ok(row.and_then(|r| r.as_object().cloned()))
    }

    /// Create a row from `values` (an object of column values). Returns
    /// the row as stored (defaults filled in).
    pub async fn create(
        &self,
        name: &str,
        values: Json,
        actor: &Actor,
    ) -> Result<Map<String, Json>, SaveError> {
        self.save(name, None, values, actor).await
    }

    /// Change the given columns of row `id`.
    pub async fn update(
        &self,
        name: &str,
        id: i64,
        values: Json,
        actor: &Actor,
    ) -> Result<Map<String, Json>, SaveError> {
        self.save(name, Some(id), values, actor).await
    }

    async fn save(
        &self,
        name: &str,
        id: Option<i64>,
        values: Json,
        actor: &Actor,
    ) -> Result<Map<String, Json>, SaveError> {
        let m = self.model(name)?;
        let life = crate::of(&self.db);
        let action = if id.is_some() {
            Action::Update
        } else {
            Action::Create
        };
        let Json::Object(given) = values else {
            return Err(SaveError::Other(anyhow::anyhow!(
                "model `{name}`: values are a JSON object of columns"
            )));
        };
        let cols = self.columns(&m).await?;
        let errs = precheck(&m, &cols, &given, id.is_some());
        if !errs.is_empty() {
            return Err(SaveError::Invalid(errs));
        }

        let mut tx = self.db.begin().await?;
        let before = match id {
            Some(id) => Some(lock_row(&mut tx, &m, id).await?),
            None => None,
        };
        let mut values = given;
        if life.has_before(&m.name, action) {
            let mut full = before.clone().unwrap_or_default();
            full.extend(values.clone());
            let ch = Change::new(action, &m.name, id, actor.clone(), before.clone(), full, tx);
            let ch = life.run_before(ch).await?;
            let (t, full, set) = ch.into_parts();
            tx = t;
            let mut errs = FieldErrors::default();
            for f in set {
                if !cols.iter().any(|c| c == &f) {
                    errs.push(&f, format!("is not a column of `{}`", m.table));
                    continue;
                }
                let v = full.get(&f).cloned().unwrap_or(Json::Null);
                if let Some(r) = m.rules(&f)
                    && let Err(e) = r.check(Some(&v))
                {
                    errs.push(&f, e);
                }
                values.insert(f, v);
            }
            if !errs.is_empty() {
                return Err(SaveError::Invalid(errs));
            }
        }
        // The record as it will be: checks, `unique` and validators.
        let mut record = before.clone().unwrap_or_default();
        record.extend(values.clone());
        let mut errs = FieldErrors::default();
        for c in &m.checks {
            if let Some(msg) = c.run(&record) {
                errs.push(&c.field, msg);
            }
        }
        for (f, r) in &m.fields {
            if r.unique
                && values.contains_key(f)
                && !crate::rules::is_empty(&values[f])
                && taken(&mut tx, &m, f, &values, id).await?
            {
                errs.push(f, "is already used");
            }
        }
        life.run_validators(
            &Record {
                action,
                object_type: &m.name,
                values: &record,
                before: before.as_ref(),
            },
            &mut errs,
        );
        if !errs.is_empty() {
            return Err(SaveError::Invalid(errs));
        }

        let row = match id {
            None => insert(&mut tx, &m, &values).await,
            Some(id) if values.is_empty() => {
                Ok(before.clone().unwrap_or_default()).map(|r| (r, id))
            }
            Some(id) => update(&mut tx, &m, id, &values).await,
        }
        .map_err(|e| unique_violation(e, &m))?;
        let (after, key) = row;
        let ev = Event {
            id: crate::random_hex(16),
            source: "model",
            object_type: m.name.clone(),
            object_id: key.to_string(),
            action,
            actor: actor.clone(),
            before,
            after: Some(after.clone()),
            note: None,
            locale: None,
            group: None,
            sensitive: m.sensitive(),
        };
        audit::write(&mut tx, &ev).await?;
        life.run_sinks(&mut tx, &ev).await?;
        tx.commit().await?;
        life.run_after(&self.db, ev).await;
        Ok(after)
    }

    /// Delete row `id`.
    pub async fn delete(&self, name: &str, id: i64, actor: &Actor) -> Result<(), SaveError> {
        let m = self.model(name)?;
        let life = crate::of(&self.db);
        let mut tx = self.db.begin().await?;
        let before = lock_row(&mut tx, &m, id).await?;
        if life.has_before(&m.name, Action::Delete) {
            let ch = Change::new(
                Action::Delete,
                &m.name,
                Some(id),
                actor.clone(),
                Some(before.clone()),
                before.clone(),
                tx,
            );
            tx = life.run_before(ch).await?.into_parts().0;
        }
        query(format!("DELETE FROM {} WHERE {} = $1", m.table, m.key))
            .bind(id)
            .execute(&mut tx)
            .await?;
        let ev = Event {
            id: crate::random_hex(16),
            source: "model",
            object_type: m.name.clone(),
            object_id: id.to_string(),
            action: Action::Delete,
            actor: actor.clone(),
            before: Some(before),
            after: None,
            note: None,
            locale: None,
            group: None,
            sensitive: m.sensitive(),
        };
        audit::write(&mut tx, &ev).await?;
        life.run_sinks(&mut tx, &ev).await?;
        tx.commit().await?;
        life.run_after(&self.db, ev).await;
        Ok(())
    }
}

async fn lock_row(tx: &mut Tx, m: &Model, id: i64) -> Result<Map<String, Json>, SaveError> {
    let sql = format!(
        "SELECT to_jsonb(m) FROM {} m WHERE m.{} = $1 FOR UPDATE",
        m.table, m.key
    );
    let row: Option<Json> = query(sql).bind(id).scalar_opt(&mut *tx).await?;
    row.and_then(|r| r.as_object().cloned())
        .ok_or_else(|| SaveError::NotFound {
            model: m.name.clone(),
            id,
        })
}

/// Another row holds `values[field]`.
async fn taken(
    tx: &mut Tx,
    m: &Model,
    field: &str,
    values: &Map<String, Json>,
    id: Option<i64>,
) -> Result<bool, SaveError> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM {t} x, jsonb_populate_record(NULL::{t}, $1) v \
         WHERE x.{f} = v.{f} AND x.{k} IS DISTINCT FROM $2)",
        t = m.table,
        f = field,
        k = m.key
    );
    Ok(query(sql)
        .bind(Json::Object(values.clone()))
        .bind(id)
        .scalar(&mut *tx)
        .await?)
}

fn col_list(values: &Map<String, Json>) -> Vec<&str> {
    // Keys are checked against the table's columns before this.
    values.keys().map(String::as_str).collect()
}

async fn insert(
    tx: &mut Tx,
    m: &Model,
    values: &Map<String, Json>,
) -> Result<(Map<String, Json>, i64), sqlx::Error> {
    let cols = col_list(values);
    let sql = if cols.is_empty() {
        format!(
            "INSERT INTO {} AS m DEFAULT VALUES RETURNING to_jsonb(m)",
            m.table
        )
    } else {
        format!(
            "INSERT INTO {t} AS m ({c}) SELECT {c} FROM jsonb_populate_record(NULL::{t}, $1) \
             RETURNING to_jsonb(m)",
            t = m.table,
            c = cols.join(", ")
        )
    };
    let mut q = query(sql);
    if !cols.is_empty() {
        q = q.bind(Json::Object(values.clone()));
    }
    let row: Json = q.scalar(&mut *tx).await?;
    let row = row.as_object().cloned().unwrap_or_default();
    let key = row.get(&m.key).and_then(Json::as_i64).unwrap_or_default();
    Ok((row, key))
}

async fn update(
    tx: &mut Tx,
    m: &Model,
    id: i64,
    values: &Map<String, Json>,
) -> Result<(Map<String, Json>, i64), sqlx::Error> {
    let sets: Vec<String> = col_list(values)
        .iter()
        .map(|c| format!("{c} = v.{c}"))
        .collect();
    let sql = format!(
        "UPDATE {t} AS m SET {s} FROM jsonb_populate_record(NULL::{t}, $2) AS v \
         WHERE m.{k} = $1 RETURNING to_jsonb(m)",
        t = m.table,
        s = sets.join(", "),
        k = m.key
    );
    let row: Json = query(sql)
        .bind(id)
        .bind(Json::Object(values.clone()))
        .scalar(&mut *tx)
        .await?;
    Ok((row.as_object().cloned().unwrap_or_default(), id))
}

/// A unique index's refusal, as a field error where it is clear which.
fn unique_violation(e: sqlx::Error, m: &Model) -> SaveError {
    if let sqlx::Error::Database(d) = &e
        && d.code().as_deref() == Some("23505")
    {
        let mut errs = FieldErrors::default();
        let field = d
            .constraint()
            .and_then(|c| m.fields.iter().find(|(f, _)| c.contains(f.as_str())))
            .map(|(f, _)| f.as_str())
            .unwrap_or("_");
        errs.push(field, "is already used");
        return SaveError::Invalid(errs);
    }
    SaveError::Other(e.into())
}

/// Every registered model is well formed and its name is not a content
/// type's (`types`): they share hooks and webhook names.
pub fn check_models(life: &Lifecycle, types: &[&str]) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for m in life.models() {
        m.well_formed()?;
        if !seen.insert(m.name.as_str()) {
            return Err(format!("model `{}` is registered twice", m.name));
        }
        if types.contains(&m.name.as_str()) {
            return Err(format!(
                "model `{}` has the name of a content type; pick another",
                m.name
            ));
        }
    }
    Ok(())
}
