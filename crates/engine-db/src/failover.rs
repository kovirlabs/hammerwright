//! Database failover and read replicas (DECISIONS.md, "Database
//! resilience").
//!
//! **The primary.** `[database] url` may list several hosts,
//! `postgres://u@db1,db2:5433/site?target_session_attrs=read-write`, as
//! libpq does. A [`Target`] holds one set of connection settings per host
//! and which one is current. Connecting tries the current host first,
//! then the others in order; with `read-write` (or `primary`) a host in
//! recovery (a standby) is passed over. When another host answers, it
//! becomes current: every pool made from this target (the shared pool,
//! the control room's, the `LISTEN` pools) switches its connection
//! settings at once (`Pool::set_connect_options`), and connections opened
//! before the switch are dropped when next checked out
//! ([`Target::stale`]) instead of being handed to a query. Nothing
//! restarts. The switch happens wherever a connection is made: the health
//! probe after a query saw the server go away, and the publish lock's
//! session, which checks every two seconds and so notices a failover even
//! on an idle node.
//!
//! **Replicas.** `[database] replica_urls` names streaming replicas. Each
//! has a pool of its own and a guard task that asks it for its lag once a
//! second; a replica that lags more than `replica_max_lag` or doesn't
//! answer is left out until it is back ([`Replicas::pick`]). Only reads
//! that may see a moment-old state go there: a signed-out visitor's
//! request-rendered page ([`crate::Db::pinned_read`]), and within it only
//! until the first statement that writes.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sqlx::Connection as _;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool};

/// One logical database server: the hosts of a (multi-host) URL.
pub struct Target {
    cands: Vec<PgConnectOptions>,
    /// Pass over hosts in recovery (`target_session_attrs=read-write`).
    read_write: bool,
    current: AtomicUsize,
    origin: Instant,
    /// When `current` last changed (ms since `origin`; 0: never).
    switched_at: AtomicU64,
    /// Pools whose connection settings follow `current`.
    pools: std::sync::Mutex<Vec<PgPool>>,
    /// One search at a time.
    finding: tokio::sync::Mutex<()>,
    /// [`Target::primary`]: reached since the last failure, and how often
    /// it was lost.
    reached: AtomicBool,
    losses: AtomicU64,
}

/// Whether this process has reached a writable primary since it last
/// failed to ([`Target::primary`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Primary {
    /// `None`: the URL doesn't ask for a writable server
    /// (`target_session_attrs=read-write`), so nobody checks.
    pub reachable: Option<bool>,
    /// Times it went from reached to lost since the process started.
    pub losses: u64,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("hosts", &self.cands.len())
            .field("read_write", &self.read_write)
            .field("current", &self.current.load(Ordering::Relaxed))
            .finish()
    }
}

impl Target {
    pub(crate) fn new(cands: Vec<PgConnectOptions>, read_write: bool) -> Target {
        assert!(!cands.is_empty(), "a database target has at least one host");
        Target {
            cands,
            read_write,
            current: AtomicUsize::new(0),
            origin: Instant::now(),
            switched_at: AtomicU64::new(0),
            pools: std::sync::Mutex::new(Vec::new()),
            finding: tokio::sync::Mutex::new(()),
            reached: AtomicBool::new(false),
            losses: AtomicU64::new(0),
        }
    }

    /// Whether connecting passes over servers that can't take writes.
    pub fn read_write(&self) -> bool {
        self.read_write
    }

    /// What connecting last found (two atomic loads, never a query).
    pub fn primary(&self) -> Primary {
        Primary {
            reachable: self
                .read_write
                .then(|| self.reached.load(Ordering::Acquire)),
            losses: self.losses.load(Ordering::Relaxed),
        }
    }

    /// A connection to the primary was made, and checked to be writable.
    pub(crate) fn note_reached(&self) {
        self.reached.store(true, Ordering::Release);
    }

    /// A session on the primary broke, or no host answered as one.
    pub(crate) fn note_lost(&self) {
        if self.reached.swap(false, Ordering::AcqRel) {
            self.losses.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The current host's connection settings.
    pub fn current(&self) -> PgConnectOptions {
        self.cands[self.current.load(Ordering::Acquire)].clone()
    }

    /// `host:port` of the current host, for messages.
    pub fn current_host(&self) -> String {
        host_of(&self.current())
    }

    /// Whether connecting may pick another host than the current one.
    pub fn searches(&self) -> bool {
        self.cands.len() > 1 || self.read_write
    }

    /// Make `pool` follow this target's current host.
    pub(crate) fn register(&self, pool: &PgPool) {
        if !self.searches() {
            return;
        }
        let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
        pools.retain(|p| !p.is_closed());
        pools.push(pool.clone());
    }

    /// Whether a connection `age` old was opened before the last switch
    /// (to the old primary): dropped instead of used.
    #[inline]
    pub(crate) fn stale(&self, age: Duration) -> bool {
        let s = self.switched_at.load(Ordering::Relaxed);
        s != 0 && (self.origin.elapsed().saturating_sub(age).as_millis() as u64) < s
    }

    /// Open one connection to the primary: the current host if it answers
    /// (and, for `read-write`, isn't in recovery), else the first other
    /// host that does, which becomes current. Each attempt is bounded by
    /// `each`.
    pub async fn connect(&self, each: Duration) -> Result<PgConnection, sqlx::Error> {
        let r = self.find(each).await;
        match &r {
            Ok(_) => self.note_reached(),
            Err(_) => self.note_lost(),
        }
        r
    }

    async fn find(&self, each: Duration) -> Result<PgConnection, sqlx::Error> {
        if !self.searches() {
            return attempt(&self.cands[0], false, each).await;
        }
        let start = self.current.load(Ordering::Acquire);
        if let Ok(c) = attempt(&self.cands[start], self.read_write, each).await {
            return Ok(c);
        }
        // Several callers at once (a burst of failing queries): one search.
        let _one = self.finding.lock().await;
        let now = self.current.load(Ordering::Acquire);
        if now != start {
            // Another caller found it meanwhile.
            if let Ok(c) = attempt(&self.cands[now], self.read_write, each).await {
                return Ok(c);
            }
        }
        let n = self.cands.len();
        let mut last = None;
        // The others in order, the one that just failed last.
        for i in 1..=n {
            let idx = (start + i) % n;
            if idx == now && now != start {
                continue;
            }
            match attempt(&self.cands[idx], self.read_write, each).await {
                Ok(c) => {
                    if idx != now {
                        self.switch(idx);
                    }
                    return Ok(c);
                }
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| sqlx::Error::Io(std::io::ErrorKind::NotConnected.into())))
    }

    fn switch(&self, idx: usize) {
        self.current.store(idx, Ordering::Release);
        self.switched_at.store(
            (self.origin.elapsed().as_millis() as u64).max(1),
            Ordering::Relaxed,
        );
        let opts = self.cands[idx].clone();
        let pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
        for p in pools.iter().filter(|p| !p.is_closed()) {
            p.set_connect_options(opts.clone());
        }
        eprintln!(
            "database: the primary is now {} (failover); connections to the old one are dropped",
            host_of(&opts)
        );
    }
}

/// One connection to one host, checked to be writable when `read_write`.
async fn attempt(
    opts: &PgConnectOptions,
    read_write: bool,
    each: Duration,
) -> Result<PgConnection, sqlx::Error> {
    let timed_out = || sqlx::Error::Io(std::io::ErrorKind::TimedOut.into());
    let mut c = tokio::time::timeout(each, PgConnection::connect_with(opts))
        .await
        .map_err(|_| timed_out())??;
    if read_write {
        let standby = tokio::time::timeout(
            each,
            sqlx::query_scalar::<_, bool>("SELECT pg_is_in_recovery()").fetch_one(&mut c),
        )
        .await
        .map_err(|_| timed_out())??;
        if standby {
            let _ = c.close().await;
            return Err(sqlx::Error::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                format!("{} is a standby (read-only)", host_of(opts)),
            )));
        }
    }
    Ok(c)
}

pub(crate) fn host_of(o: &PgConnectOptions) -> String {
    format!("{}:{}", o.get_host(), o.get_port())
}

/// How often a replica's lag is asked for.
pub const LAG_EVERY: Duration = Duration::from_secs(1);

/// The site's read replicas and whether each may serve reads now.
#[derive(Default)]
pub struct Replicas {
    list: Vec<Replica>,
    next: AtomicUsize,
}

impl std::fmt::Debug for Replicas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replicas")
            .field("count", &self.list.len())
            .finish()
    }
}

pub struct Replica {
    pub db: crate::Db,
    /// `host:port`, for messages and `engine doctor`.
    pub name: String,
    usable: AtomicBool,
    /// Last lag seen (ms), or `u64::MAX` when it didn't answer.
    lag_ms: AtomicU64,
}

/// One replica's state, for `engine doctor` and the tests.
#[derive(Debug, Clone)]
pub struct ReplicaStatus {
    pub name: String,
    pub usable: bool,
    /// `None`: didn't answer.
    pub lag: Option<Duration>,
}

impl Replicas {
    pub(crate) fn new(list: Vec<(crate::Db, String)>) -> Replicas {
        Replicas {
            list: list
                .into_iter()
                .map(|(db, name)| Replica {
                    db,
                    name,
                    usable: AtomicBool::new(false),
                    lag_ms: AtomicU64::new(u64::MAX),
                })
                .collect(),
            next: AtomicUsize::new(0),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// A replica that may serve a read now (in turn), or `None`: read from
    /// the primary.
    pub fn pick(&self) -> Option<&crate::Db> {
        let n = self.list.len();
        if n == 0 {
            return None;
        }
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        (0..n)
            .map(|i| &self.list[(start + i) % n])
            .find(|r| r.usable.load(Ordering::Relaxed))
            .map(|r| &r.db)
    }

    pub fn status(&self) -> Vec<ReplicaStatus> {
        self.list
            .iter()
            .map(|r| {
                let lag = r.lag_ms.load(Ordering::Relaxed);
                ReplicaStatus {
                    name: r.name.clone(),
                    usable: r.usable.load(Ordering::Relaxed),
                    lag: (lag != u64::MAX).then(|| Duration::from_millis(lag)),
                }
            })
            .collect()
    }

    /// Ask every replica for its lag now (the guard does it every
    /// [`LAG_EVERY`]).
    pub async fn check(&self, max_lag: Duration) {
        for r in &self.list {
            let lag = lag(&r.db).await;
            let ok = lag.is_some_and(|l| l <= max_lag);
            r.lag_ms.store(
                lag.map_or(u64::MAX, |l| l.as_millis() as u64),
                Ordering::Relaxed,
            );
            let was = r.usable.swap(ok, Ordering::Relaxed);
            if was != ok {
                match (ok, lag) {
                    (true, _) => eprintln!("database: replica {} serves reads again", r.name),
                    (false, Some(l)) => eprintln!(
                        "database: replica {} is {:.1} s behind (limit {:.1} s); its reads go \
                         to the primary until it catches up",
                        r.name,
                        l.as_secs_f64(),
                        max_lag.as_secs_f64()
                    ),
                    (false, None) => eprintln!(
                        "database: replica {} doesn't answer; its reads go to the primary",
                        r.name
                    ),
                }
            }
        }
    }

    /// The guard: [`Replicas::check`] every [`LAG_EVERY`] while `alive`
    /// (held weakly: the guard ends with the last `Db` clone).
    pub(crate) fn guard(me: std::sync::Weak<Replicas>, max_lag: Duration) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        rt.spawn(async move {
            loop {
                {
                    let Some(r) = me.upgrade() else { return };
                    r.check(max_lag).await;
                }
                tokio::time::sleep(LAG_EVERY).await;
            }
        });
    }
}

/// How far `db` (a replica) is behind its primary; zero when it has
/// replayed all it received (an idle primary sends nothing, so the last
/// replayed transaction's age alone would grow without lag) or when it is
/// no longer in recovery (promoted). `None`: it didn't answer.
async fn lag(db: &crate::Db) -> Option<Duration> {
    let q = sqlx::query_scalar::<_, f64>(
        "SELECT CASE WHEN NOT pg_is_in_recovery() \
              OR pg_last_wal_receive_lsn() = pg_last_wal_replay_lsn() THEN 0 \
         ELSE coalesce(extract(epoch FROM clock_timestamp() - pg_last_xact_replay_timestamp()), \
              1e9) END::float8",
    )
    .fetch_one(db.pool());
    match tokio::time::timeout(Duration::from_secs(2), q).await {
        Ok(Ok(s)) => Some(Duration::from_secs_f64(s.clamp(0.0, 1e9))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_primary_is_lost_once_and_reached_again() {
        let t = Target::new(vec![PgConnectOptions::new_without_pgpass()], true);
        let seen = |reachable, losses| Primary {
            reachable: Some(reachable),
            losses,
        };
        // Not reached yet: a failure now loses nothing.
        t.note_lost();
        assert_eq!(t.primary(), seen(false, 0));
        t.note_reached();
        assert_eq!(t.primary(), seen(true, 0));
        // Everything that notices the same outage counts it once.
        t.note_lost();
        t.note_lost();
        assert_eq!(t.primary(), seen(false, 1));
        t.note_reached();
        assert_eq!(t.primary(), seen(true, 1));
    }

    #[test]
    fn without_read_write_nobody_knows() {
        let t = Target::new(vec![PgConnectOptions::new_without_pgpass()], false);
        t.note_reached();
        assert_eq!(t.primary().reachable, None);
    }
}
