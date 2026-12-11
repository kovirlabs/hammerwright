//! Feature flags: named on/off switches per site, read from memory.
//!
//! Run-time code asks [`Flags::is_on`]: a read lock and a hash lookup, no
//! query. The server loads the table at start and reloads it every
//! [`REFRESH`] (a change made by another process, `engine flags on`, is
//! seen within that); a change made through the same process (the control
//! panel) is in its cache at once. A flag nobody set is off.
//!
//! Every change is one transaction with its audit entry (`flag.on`,
//! `flag.off`, `flag.delete`, object type `flag`).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Result, bail};
use engine_db::{Db, Timestamp};
use serde_json::{Map, Value as Json, json};

use crate::{Actor, sql};

/// How often the server reloads the flags.
pub const REFRESH: Duration = Duration::from_secs(15);

/// One flag as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Flag {
    pub name: String,
    pub enabled: bool,
    pub updated_at: Timestamp,
}

/// The site's flags, shared by the server's tasks.
#[derive(Clone, Default)]
pub struct Flags {
    map: Arc<RwLock<Arc<HashMap<String, bool>>>>,
}

impl std::fmt::Debug for Flags {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.snapshot().iter()).finish()
    }
}

/// A flag name: 1 to 64 of `a-z0-9_.-`, starting with a letter or digit.
pub fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        })
}

impl Flags {
    /// No flags (all off) until [`Self::reload`].
    pub fn new() -> Flags {
        Flags::default()
    }

    /// Load the flags from the database.
    pub async fn load(db: &Db) -> Result<Flags> {
        let f = Flags::new();
        f.reload(db).await?;
        Ok(f)
    }

    /// Whether flag `name` is on (unknown: off). No query.
    #[inline]
    pub fn is_on(&self, name: &str) -> bool {
        self.map
            .read()
            .expect("flags lock")
            .get(name)
            .copied()
            .unwrap_or(false)
    }

    /// Every flag and its state, as cached.
    pub fn snapshot(&self) -> Arc<HashMap<String, bool>> {
        self.map.read().expect("flags lock").clone()
    }

    /// Read the table again.
    pub async fn reload(&self, db: &Db) -> Result<()> {
        let rows = list(db).await?;
        let map: HashMap<String, bool> = rows.into_iter().map(|f| (f.name, f.enabled)).collect();
        *self.map.write().expect("flags lock") = Arc::new(map);
        Ok(())
    }

    /// Turn `name` on or off, with its audit entry; this cache sees it at
    /// once.
    pub async fn set(&self, db: &Db, actor: &Actor, name: &str, enabled: bool) -> Result<()> {
        set(db, actor, name, enabled).await?;
        let mut w = self.map.write().expect("flags lock");
        let mut m = (**w).clone();
        m.insert(name.to_string(), enabled);
        *w = Arc::new(m);
        Ok(())
    }
}

/// Every flag, by name.
pub async fn list(db: &Db) -> Result<Vec<Flag>> {
    Ok(sql::LIST_FLAGS.q().fetch_all(db).await?)
}

/// Turn `name` on or off in the database, audited in the same transaction.
pub async fn set(db: &Db, actor: &Actor, name: &str, enabled: bool) -> Result<()> {
    if !valid_name(name) {
        bail!("a flag name is 1 to 64 of a-z, 0-9, `_`, `.` and `-`: {name:?}");
    }
    let mut tx = db.begin().await?;
    let created: bool = sql::SET_FLAG
        .bind(name)
        .bind(enabled)
        .scalar(&mut tx)
        .await?;
    let mut changes = Map::new();
    changes.insert("enabled".into(), json!(enabled));
    if created {
        changes.insert("created".into(), json!(true));
    }
    let action = if enabled { "flag.on" } else { "flag.off" };
    audit(&mut tx, actor, action, name, changes).await?;
    tx.commit().await?;
    Ok(())
}

/// Forget flag `name` (it reads as off), audited. `false`: there was none.
pub async fn delete(db: &Db, actor: &Actor, name: &str) -> Result<bool> {
    let mut tx = db.begin().await?;
    let n = sql::DELETE_FLAG.bind(name).execute(&mut tx).await?;
    if n > 0 {
        audit(&mut tx, actor, "flag.delete", name, Map::new()).await?;
    }
    tx.commit().await?;
    Ok(n > 0)
}

async fn audit(
    tx: &mut engine_db::Tx,
    actor: &Actor,
    action: &str,
    name: &str,
    changes: Map<String, Json>,
) -> Result<()> {
    sql::INSERT_AUDIT
        .bind(actor.kind.as_str())
        .bind(actor.name.as_deref())
        .bind(actor.request_id.as_deref())
        .bind(action)
        .bind("control")
        .bind("flag")
        .bind(name)
        .bind(Json::Object(changes))
        .bind(None::<String>)
        .bind(actor.batch.as_deref())
        .bind(None::<String>)
        .bind(None::<String>)
        .execute(tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for ok in ["beta", "new-checkout", "a.b_c-9", "0day"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "Beta", "-x", "a b", "é", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn unknown_flags_are_off_and_reads_take_no_query() {
        let f = Flags::new();
        assert!(!f.is_on("beta"));
        *f.map.write().unwrap() = Arc::new(HashMap::from([("beta".to_string(), true)]));
        assert!(f.clone().is_on("beta"), "clones share the cache");
    }
}
