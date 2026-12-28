//! Accounts named by a site's tables (DECISIONS.md, "Accounts in the users
//! database"). Accounts may be in another database, so a column that holds
//! an account's id has no foreign key: its migration declares it with
//! `SELECT engine_user_ref('<table>', '<column>', 'delete' | 'set null')`,
//! and [`user_gone`] does that to every declared column once the account is
//! deleted (`engine_auth::outbox`).

use anyhow::Result;

use crate::Migration;
use crate::sql::{Exec, query};

/// The shared part: every feature whose tables name accounts puts it before
/// its own (it runs once however many list it).
pub fn migrations() -> Vec<Migration> {
    vec![Migration::new(
        "refs/0001_users",
        include_str!("../migrations/refs_0001_users.sql"),
    )]
}

/// Run the declared clean-up for the deleted account `id` in the site's
/// database. Harmless to repeat.
pub async fn user_gone(ex: impl Exec, id: i64) -> Result<()> {
    query("SELECT engine_user_gone($1)")
        .bind(id)
        .execute(ex)
        .await?;
    Ok(())
}
