//! The publish leader lock: of all the engine processes serving one site
//! (one database), exactly one publishes (DECISIONS.md, "Several engine
//! nodes on one database").
//!
//! The lease is a session advisory lock (`pg_try_advisory_lock`) on a
//! connection of its own, outside the pool. Advisory locks are local to a
//! database and each site has its own database, so a constant key is
//! site-scoped. PostgreSQL releases the lock when the session ends: the
//! process stops or is killed (the socket closes), or its connection is
//! lost. The session sets short server-side TCP keepalives, so a leader
//! whose machine vanished without closing its socket is noticed within
//! about [`SERVER_NOTICES`] too.
//!
//! The leader checks its connection every [`HEARTBEAT`]; when a check fails
//! it stops being the leader at once (before PostgreSQL may have released
//! the lock: never two leaders by this side's view), drops the connection
//! and tries again. A follower tries to take the lock every [`RETRY`] on its
//! own idle connection, so a takeover after the leader died is bounded by
//! the server noticing plus one retry.
//!
//! After a database failover the leader's check fails, it reconnects to
//! the new primary and takes the lock there; the session lock on the old
//! primary went with it.
//!
//! A sleeping database (`sleep`) is left alone: the leader's connection is
//! idle and of this process, so it never holds the database awake, and
//! nobody leads while it sleeps (there is nothing to publish).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use sqlx::Connection as _;
use tokio::sync::watch;

use crate::Db;

/// The advisory lock key of the publisher (`hashtext` would do too; a
/// constant keeps it readable in `pg_locks`: "HW-PUBL").
pub const PUBLISH_KEY: i64 = 0x0048_572d_5055_424c;

/// How often the leader checks that its session is alive.
pub const HEARTBEAT: Duration = Duration::from_secs(2);
/// How often a follower tries to take the lock.
pub const RETRY: Duration = Duration::from_secs(2);
/// How long one check or attempt may take.
const ATTEMPT: Duration = Duration::from_secs(3);
/// Upper bound for the server to notice a vanished leader (keepalives:
/// idle 5 s, then 3 probes 2 s apart; `tcp_user_timeout` 10 s).
pub const SERVER_NOTICES: Duration = Duration::from_secs(11);

/// Whether this process holds the lock; cheap to clone and to ask.
#[derive(Clone)]
pub struct Leader {
    state: watch::Receiver<bool>,
    _keep: Arc<watch::Sender<bool>>,
}

impl std::fmt::Debug for Leader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Leader")
            .field("leading", &self.is_leader())
            .finish()
    }
}

impl Leader {
    /// Contend for lock `key` until `shutdown` resolves (the lock is
    /// released then, by closing the session). Call inside the runtime that
    /// should drive the connection.
    pub fn spawn(db: &Db, key: i64, shutdown: impl Future<Output = ()> + Send + 'static) -> Leader {
        let (tx, rx) = watch::channel(false);
        let tx = Arc::new(tx);
        let db = db.clone();
        let t = tx.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = shutdown => {}
                _ = contend(db, key, &t) => {}
            }
            t.send_replace(false);
        });
        Leader {
            state: rx,
            _keep: tx,
        }
    }

    /// Always the leader: a process that runs alone by construction (a
    /// command holding the lock itself, a test).
    pub fn always() -> Leader {
        let (tx, rx) = watch::channel(true);
        Leader {
            state: rx,
            _keep: Arc::new(tx),
        }
    }

    pub fn is_leader(&self) -> bool {
        *self.state.borrow()
    }

    /// Resolves when this process leads (at once if it does).
    pub async fn wait_leader(&self) {
        let _ = self.state.clone().wait_for(|l| *l).await;
    }

    /// Resolves when this process stops leading (at once if it does not).
    pub async fn wait_lost(&self) {
        let _ = self.state.clone().wait_for(|l| !*l).await;
    }

    /// Changes of [`Leader::is_leader`].
    pub fn watch(&self) -> watch::Receiver<bool> {
        self.state.clone()
    }
}

async fn contend(db: Db, key: i64, tx: &watch::Sender<bool>) {
    let mut said_follow = false;
    loop {
        if db.health().is_asleep() {
            db.health().wait_up().await;
            continue;
        }
        let mut c = match connect(&db).await {
            Ok(c) => c,
            Err(e) => {
                if !db.health().is_down() && !db.health().is_asleep() {
                    eprintln!("publish lock: connecting: {e:#}; retrying");
                }
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        // Follow until the lock is free (or the connection fails).
        let taken = loop {
            match tokio::time::timeout(
                ATTEMPT,
                sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
                    .bind(key)
                    .fetch_one(&mut c),
            )
            .await
            {
                Ok(Ok(true)) => break true,
                Ok(Ok(false)) => {
                    if !said_follow {
                        println!("Publish lock held by another engine process: following");
                        said_follow = true;
                    }
                    tokio::time::sleep(RETRY).await;
                }
                _ => {
                    // The session broke: an idle node notices here first
                    // (a sleeping database is no failure).
                    if !db.health().is_asleep() {
                        db.direct().note_lost();
                    }
                    break false;
                }
            }
            if db.health().is_asleep() {
                break false;
            }
        };
        if taken {
            println!("Publish lock taken: this process publishes");
            said_follow = false;
            tx.send_replace(true);
            // Lead until a check fails.
            loop {
                tokio::time::sleep(HEARTBEAT).await;
                let ok = matches!(tokio::time::timeout(ATTEMPT, c.ping()).await, Ok(Ok(())));
                if !ok || db.health().is_asleep() {
                    break;
                }
            }
            tx.send_replace(false);
            if !db.health().is_asleep() {
                db.direct().note_lost();
                eprintln!("publish lock: lost the database session; no longer publishing");
            }
        }
        // Closing the session releases the lock (if it still exists).
        let _ = tokio::time::timeout(ATTEMPT, c.close()).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn connect(db: &Db) -> anyhow::Result<sqlx::PgConnection> {
    // `direct_url` when one is set (a pooler in transaction mode would
    // drop a session lock with the transaction), and after a failover the
    // new primary: the check below fails on the old one's session, and
    // this finds the new one, so the lock is taken again there
    // (`crate::failover`).
    let mut c = db.direct().connect(ATTEMPT).await?;
    // The server notices a vanished peer within SERVER_NOTICES. Settings
    // any role may change for its own session; best effort (a pooler may
    // refuse them).
    let _ = sqlx::raw_sql(
        "SET tcp_keepalives_idle = 5; SET tcp_keepalives_interval = 2; \
         SET tcp_keepalives_count = 3; SET tcp_user_timeout = 10000",
    )
    .execute(&mut c)
    .await;
    Ok(c)
}

/// Lock `key` held by a command (`engine rebuild`) for as long as this
/// lives: the session that holds it closes on drop, which releases it.
pub struct Held {
    _conn: sqlx::PgConnection,
}

/// Take lock `key` once, for a command run by hand, through `direct_url`
/// like the serving nodes. `Ok(None)` when someone else holds it (a node
/// leads: its builds would race this one).
pub async fn try_take(db: &Db, key: i64) -> anyhow::Result<Option<Held>> {
    let mut c = db.direct().connect(ATTEMPT).await?;
    let taken: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(key)
        .fetch_one(&mut c)
        .await?;
    Ok(taken.then_some(Held { _conn: c }))
}

/// Who holds lock `key` now (`engine doctor`): the holder's
/// `application_name` (`hammerwright-engine-<pid>`) and client address,
/// or `None` when nobody leads; and how many engine processes are
/// connected to this database.
pub async fn holder(db: &Db, key: i64) -> anyhow::Result<(Option<String>, i64)> {
    // A bigint advisory key is stored split: high half in `classid`, low
    // half in `objid`, `objsubid` 1.
    let (hi, lo) = ((key >> 32) as u32 as i64, (key & 0xffff_ffff) as u32 as i64);
    let who: Option<String> = sqlx::query_scalar(
        "SELECT coalesce(a.application_name, '?') || coalesce(' from ' || host(a.client_addr), '') \
         FROM pg_locks l LEFT JOIN pg_stat_activity a ON a.pid = l.pid \
         WHERE l.locktype = 'advisory' AND l.granted AND l.database = \
         (SELECT oid FROM pg_database WHERE datname = current_database()) \
         AND l.classid::bigint = $1 AND l.objid::bigint = $2 AND l.objsubid = 1",
    )
    .bind(hi)
    .bind(lo)
    .fetch_optional(db.pool())
    .await?;
    let engines: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT application_name) FROM pg_stat_activity \
         WHERE datname = current_database() AND application_name LIKE 'hammerwright-engine-%'",
    )
    .fetch_one(db.pool())
    .await?;
    Ok((who, engines))
}
