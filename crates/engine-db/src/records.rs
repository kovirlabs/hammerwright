//! Federation-ready records (D004): the site's cell identity, record ids
//! and the hybrid logical clock that every site-data table shares.
//!
//! A records table has, besides its `bigserial` id (still the local join
//! key): `record_id` (a UUIDv7, the identity for sync and the API),
//! `origin_cell` (the cell that created the row), `hlc` (the hybrid
//! logical clock timestamp of its last write), `deleted` (a delete
//! marker), `owner` (the site's owning organisation, the key row-level
//! security uses) and `published`. A `BEFORE` trigger stamps them on every
//! write, so every write path gets them; the backfill of existing rows is
//! `engine_records_adopt` (see `migrations/records_0001_cell.sql`).
//!
//! Cell-local tables (sessions, jobs, rate limits, webhook deliveries,
//! audit) stay as they are.

use std::fmt;

use anyhow::{Context, Result};

use crate::migrate::Target;
use crate::{Db, Migration};

/// The shared part, before any feature's records tables: the cell, the
/// UUIDv7 and clock functions, the stamp trigger and the adopt/drop
/// helpers. Every feature with a records table puts it first in its list;
/// a migration list may name it more than once (it runs once). Both of a
/// site's databases have it: organisations are records too.
pub fn migrations() -> Vec<Migration> {
    vec![
        Migration::new(
            "records/0001_cell",
            include_str!("../migrations/records_0001_cell.sql"),
        )
        .for_target(Target::Both),
    ]
}

/// The SQL that makes `table` a records table (in a migration), with its
/// creation and last-change columns for the backfill. `published` is a
/// boolean expression over the row (a generated column), or `None` for a
/// plain column that defaults to `default_published`.
pub fn adopt_sql(
    table: &str,
    created: &str,
    updated: &str,
    published: Option<&str>,
    default_published: bool,
) -> String {
    let p = match published {
        Some(e) => format!("'{}'", e.replace('\'', "''")),
        None => "NULL".into(),
    };
    format!(
        "SELECT engine_records_adopt('{table}', '{created}', '{updated}', {p}, {default_published});\n"
    )
}

/// The down step of [`adopt_sql`].
pub fn drop_sql(table: &str) -> String {
    format!("SELECT engine_records_drop('{table}');\n")
}

/// The identity of a cell (one site's database): a UUIDv7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CellId(pub [u8; 16]);

impl CellId {
    pub fn parse(s: &str) -> Option<Self> {
        let hex: String = s.chars().filter(|c| *c != '-').collect();
        if hex.len() != 32 {
            return None;
        }
        let mut b = [0u8; 16];
        for (i, out) in b.iter_mut().enumerate() {
            *out = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
        }
        Some(Self(b))
    }
}

impl fmt::Display for CellId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, b) in self.0.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

/// A hybrid logical clock timestamp: Unix milliseconds in the high bits,
/// a counter in the low 16. Orders like the events it stamps: a write
/// after another (on this cell, or after seeing the other cell's
/// timestamp) has a larger one. Ties between cells are broken by the
/// origin cell and record id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Hlc(pub i64);

impl Hlc {
    pub const COUNTER_BITS: u32 = 16;

    pub fn new(wall_ms: i64, counter: u16) -> Self {
        Self((wall_ms << Self::COUNTER_BITS) | i64::from(counter))
    }

    /// Unix milliseconds of the wall-clock part.
    pub fn wall_ms(self) -> i64 {
        self.0 >> Self::COUNTER_BITS
    }

    pub fn counter(self) -> u16 {
        (self.0 & 0xffff) as u16
    }
}

impl fmt::Display for Hlc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.wall_ms(), self.counter())
    }
}

/// The site's cell: its identity and owning organisation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub id: CellId,
    pub owner: Option<i64>,
}

/// Reads the site's cell (generated once by `records/0001_cell`).
pub async fn cell(db: &Db) -> Result<Cell> {
    let row: (String, Option<i64>) = crate::query("SELECT id::text, owner FROM engine_cell")
        .fetch_one(db)
        .await
        .context("reading the site's cell (engine migrate)")?;
    Ok(Cell {
        id: CellId::parse(&row.0).context("the cell id is not a UUID")?,
        owner: row.1,
    })
}

/// Gives the users database the site's cell: the two are one cell (run by
/// `engine migrate`, as the owners; [`crate::Pools::apply`]). Records
/// already there keep the origin they were stamped with.
pub(crate) async fn share_cell(site: &Db, users: &Db) -> Result<()> {
    const HAS: &str = "SELECT to_regclass('engine_cell') IS NOT NULL";
    for db in [site, users] {
        let (has,): (bool,) = crate::query(HAS).fetch_one(db).await?;
        if !has {
            return Ok(());
        }
    }
    let c = cell(site).await?;
    crate::query(
        "UPDATE engine_cell SET id = $1::text::uuid, owner = $2
         WHERE id <> $1::text::uuid OR owner IS DISTINCT FROM $2",
    )
    .bind(c.id.to_string())
    .bind(c.owner)
    .execute(users)
    .await
    .context("giving the users database the site's cell")?;
    Ok(())
}

/// The next timestamp of this cell's clock.
pub async fn now(db: &Db) -> Result<Hlc> {
    let (v,): (i64,) = crate::query("SELECT engine_hlc()")
        .fetch_one(db)
        .await
        .context("reading the cell's clock")?;
    Ok(Hlc(v))
}

/// Moves this cell's clock past a timestamp seen from another cell, and
/// returns the clock's value after it.
pub async fn observe(db: &Db, remote: Hlc) -> Result<Hlc> {
    let (v,): (i64,) = crate::query("SELECT engine_hlc_observe($1)")
        .bind(remote.0)
        .fetch_one(db)
        .await
        .context("moving the cell's clock")?;
    Ok(Hlc(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlc_packs_wall_and_counter_in_order() {
        let a = Hlc::new(1_700_000_000_000, 0);
        let b = Hlc::new(1_700_000_000_000, 1);
        let c = Hlc::new(1_700_000_000_001, 0);
        assert!(a < b && b < c);
        assert_eq!(b.wall_ms(), 1_700_000_000_000);
        assert_eq!(b.counter(), 1);
        assert_eq!(c.to_string(), "1700000000001.0");
    }

    #[test]
    fn cell_id_round_trips() {
        let s = "0190a1b2-c3d4-7e5f-8a6b-7c8d9e0f1a2b";
        let id = CellId::parse(s).unwrap();
        assert_eq!(id.to_string(), s);
        assert!(CellId::parse("not-a-uuid").is_none());
    }

    #[test]
    fn adopt_sql_quotes_the_expression() {
        let s = adopt_sql(
            "content_post",
            "created_at",
            "updated_at",
            Some("status = 'published'"),
            true,
        );
        assert!(s.contains("'status = ''published'''"), "{s}");
        assert!(
            adopt_sql("engine_terms", "created_at", "updated_at", None, true)
                .contains("NULL, true")
        );
    }
}
