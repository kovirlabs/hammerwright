//! Each compartment's share of the pool (`engine_core::compartments`).
//!
//! Work that runs in a compartment (a request through its guard, a job, a
//! render carried to a blocking thread) takes a permit of that
//! compartment's share before it checks a connection out, and holds it as
//! long as the connection: a slow or stuck feature can hold its share and
//! no more, and the rest of the pool stays for the others. Work outside any
//! compartment (start-up, the publisher, commands, the audit log of a state
//! change) takes no permit. A share is the compartment's fraction of the
//! pool, at least one connection ([`Compartment::pool_share`]); waiting for
//! it longer than the breaker's `share_wait` fails the work and counts as a
//! failure of that compartment.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use engine_core::compartments::{COUNT, Compartment, Fault, Scope};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The permits of every compartment for one pool.
#[derive(Debug)]
pub struct Shares {
    sems: Vec<Arc<Semaphore>>,
}

impl Shares {
    pub(crate) fn new(pool: u32) -> Shares {
        Shares {
            sems: Compartment::ALL
                .iter()
                .map(|c| Arc::new(Semaphore::new(c.pool_share(pool) as usize)))
                .collect(),
        }
    }

    fn of(&self, c: Compartment) -> &Arc<Semaphore> {
        &self.sems[c as usize]
    }

    /// Permits of `c` free now (tests).
    pub(crate) fn available(&self, c: Compartment) -> usize {
        self.of(c).available_permits()
    }
}

const _: () = assert!(COUNT == 15);

/// A share permit held by one piece of work (counted in its scope's
/// `held` while it lives).
pub struct Permit {
    _permit: OwnedSemaphorePermit,
    held: Arc<AtomicUsize>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.held.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A pooled connection with the share permit it holds (given back with
/// it).
pub struct Checked {
    pub(crate) conn: sqlx::pool::PoolConnection<sqlx::Postgres>,
    _share: Option<Permit>,
}

impl Checked {
    pub(crate) fn new(
        conn: sqlx::pool::PoolConnection<sqlx::Postgres>,
        share: Option<Permit>,
    ) -> Checked {
        Checked {
            conn,
            _share: share,
        }
    }
}

impl std::ops::Deref for Checked {
    type Target = sqlx::pool::PoolConnection<sqlx::Postgres>;
    fn deref(&self) -> &Self::Target {
        &self.conn
    }
}

impl std::ops::DerefMut for Checked {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.conn
    }
}

/// A permit of the share of the compartment `s` names, waiting at most its
/// `share_wait`; `None` when this piece of work already holds one (its
/// second connection at once: waiting for its own share would never end).
pub(crate) async fn take(shares: &Shares, s: &Scope) -> Result<Option<Permit>, sqlx::Error> {
    let (c, reg) = (s.compartment, &s.registry);
    match reg.fault(c) {
        Some(Fault::DbError) => {
            return Err(sqlx::Error::Protocol(format!(
                "injected database error in {c}"
            )));
        }
        Some(Fault::ExhaustPool) => {
            tokio::time::sleep(reg.share_wait(c)).await;
            reg.note_failure(
                c,
                "its share of the database pool is used up (an injected fault)",
            );
            return Err(sqlx::Error::PoolTimedOut);
        }
        _ => {}
    }
    if s.held.load(Ordering::Acquire) > 0 {
        return Ok(None);
    }
    let held = |p| {
        s.held.fetch_add(1, Ordering::AcqRel);
        Ok(Some(Permit {
            _permit: p,
            held: s.held.clone(),
        }))
    };
    let sem = shares.of(c);
    if let Ok(p) = sem.clone().try_acquire_owned() {
        return held(p);
    }
    let wait = reg.share_wait(c);
    match tokio::time::timeout(wait, sem.clone().acquire_owned()).await {
        Ok(Ok(p)) => held(p),
        _ => {
            reg.note_failure(
                c,
                format!(
                    "its share of the database pool ({} connection(s)) stayed in use for {:.1} s",
                    reg.pool_share(c),
                    wait.as_secs_f64()
                ),
            );
            Err(sqlx::Error::PoolTimedOut)
        }
    }
}
