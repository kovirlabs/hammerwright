//! Ending what programs hold for an account: its API tokens (`api`) and the
//! access it gave to apps (`oauth`).
//!
//! Both are tables of `engine-api` in the users database. They are revoked
//! here, in the transaction that blocks the account or ends its sessions, so
//! no way of doing either can forget them, and unblocking revives nothing.

use engine_db::{Timestamp, Tx};

use crate::sql;

/// What to revoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Held {
    /// The account is blocked: API tokens and apps.
    Everything,
    /// Its sessions are ended for it: the apps it let in. API tokens were
    /// made on purpose and have their own list.
    Apps,
}

/// Revoke them after the sessions are deleted in `tx`: consent holds its
/// session's row, so an app let in at the same moment is seen here or
/// refused there. Returns how many apps lost their access.
pub(crate) async fn revoke(tx: &mut Tx, user_id: i64, held: Held) -> Result<u64, sqlx::Error> {
    let (api, apps): (bool, bool) = sql::TOKEN_TABLES.q().fetch_one(&mut *tx).await?;
    let now = Timestamp::now();
    if api && held == Held::Everything {
        sql::REVOKE_API_TOKENS
            .bind(user_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
    }
    if !apps {
        return Ok(0);
    }
    sql::REVOKE_APP_GRANTS
        .bind(user_id)
        .bind(now)
        .execute(&mut *tx)
        .await
}
