//! The register of personal data (spec v1.3, "Privacy tooling"; docs:
//! "Privacy"). Every crate with tables says for each one whose rows are
//! about a person how they are found, what an export holds and what an
//! erasure does ([`Personal`]), and names the tables that hold nothing
//! about anybody ([`Part::none`]). `engine_auth::privacy` runs it.
//!
//! A table in neither list fails `crates/engine-cli/tests/privacy.rs`
//! ([`unregistered`]), so a migration can't add one unnoticed.
//!
//! The SQL here is constant text; what is looked for is always bound:
//! `$1` the account's id (or NULL), `$2` the person's addresses in lower
//! case (`text[]`), `$3` the keyed hashes of them (`bytea[]`). The table's
//! alias is `t`.

use anyhow::Result;

use crate::Db;
use crate::sql::query;

/// What an erasure does to the rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Erase {
    /// Deleted by the erasure itself.
    Delete,
    /// Deleted with the account (a cascading key, or `engine_user_ref`
    /// with `delete`).
    WithAccount,
    /// Kept, but they stop naming the person: the `SET` list to run.
    Unlink(&'static str),
    /// Kept, and unlinked with the account (`set null`).
    UnlinkWithAccount,
    /// Left as they are; [`Personal::why`] says why.
    Keep,
}

impl Erase {
    /// `delete`, `unlink` or `keep`, for the report.
    pub fn word(self) -> &'static str {
        match self {
            Erase::Delete | Erase::WithAccount => "delete",
            Erase::Unlink(_) | Erase::UnlinkWithAccount => "unlink",
            Erase::Keep => "keep",
        }
    }
}

/// One table's rows about a person. A table may have several entries (its
/// rows can name people in more than one way).
#[derive(Debug, Clone, Copy)]
pub struct Personal {
    pub table: &'static str,
    /// In the accounts' database, not the site's.
    pub users: bool,
    /// What the rows are, in plain words.
    pub what: &'static str,
    /// The condition that finds them.
    pub find: &'static str,
    /// The `SELECT` list of the export; empty: not exported, and
    /// [`Personal::why`] says so.
    pub export: &'static str,
    pub erase: Erase,
    /// Why rows are kept, or left out of the export.
    pub why: &'static str,
    /// The condition under which a legal hold keeps a row.
    pub held: &'static str,
    /// The rows' own time: applying an erasure again after a restore
    /// leaves what is newer than the erasure.
    pub at: &'static str,
    /// Addresses the table holds of people without an account (one text
    /// column), to find those whose erasure is applied again.
    pub addresses: &'static str,
    /// The name under which the erasure's audit row says how many rows
    /// were deleted (a number, nothing about the person); empty: it doesn't.
    pub audit_count: &'static str,
    /// A row that stands in the way of an erasure, and what to do first.
    pub stop: Option<(&'static str, &'static str)>,
}

impl Personal {
    /// The defaults, for `..Personal::SITE`.
    pub const SITE: Personal = Personal {
        table: "",
        users: false,
        what: "",
        find: "false",
        export: "",
        erase: Erase::Keep,
        why: "",
        held: "",
        at: "",
        addresses: "",
        audit_count: "",
        stop: None,
    };
    /// The same for a table in the accounts' database.
    pub const USERS: Personal = Personal {
        users: true,
        ..Personal::SITE
    };
}

/// What one crate registers.
#[derive(Debug, Clone, Copy)]
pub struct Part {
    pub personal: &'static [Personal],
    /// Tables that hold nothing about a person, and what they hold.
    pub none: &'static [(&'static str, &'static str)],
}

/// The condition that a text column names the person as an actor
/// (`ada@example.org`, `ada@example.org (api)`).
#[macro_export]
macro_rules! by_actor {
    ($col:literal) => {
        concat!("lower(split_part(t.", $col, ", ' ', 1)) = ANY($2)")
    };
}

/// The condition that one of the person's addresses is a whole string in a
/// JSON column. An address inside a longer text doesn't count: that text
/// may be somebody else's.
#[macro_export]
macro_rules! in_json {
    ($col:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM unnest($2) a WHERE strpos(lower(t.",
            $col,
            "::text), '\"' || a || '\"') > 0)"
        )
    };
}

/// This crate's own tables.
pub const PART: Part = Part {
    personal: &[],
    none: &[
        ("engine_migrations", "the applied migrations"),
        ("engine_migration_progress", "batched migrations' progress"),
        ("engine_cell", "the site's own identifier"),
    ],
};

/// The tables of `db` no part lists, without the content types' own
/// (`content_*`: published content, whose authorship is in the revisions).
pub async fn unregistered(db: &Db, parts: &[Part]) -> Result<Vec<String>> {
    let known: Vec<String> = parts
        .iter()
        .flat_map(|p| {
            p.personal
                .iter()
                .map(|e| e.table)
                .chain(p.none.iter().map(|n| n.0))
        })
        .map(String::from)
        .collect();
    Ok(query(
        "SELECT c.relname::text FROM pg_class c
         WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p')
           AND NOT c.relispartition AND c.relname NOT LIKE 'content\\_%'
           AND NOT c.relname::text = ANY($1) ORDER BY 1",
    )
    .bind(known)
    .scalars(db)
    .await?)
}
