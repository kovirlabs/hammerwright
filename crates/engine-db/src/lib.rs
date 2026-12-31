//! Hammerwright's data layer: the PostgreSQL database handle ([`Db`]), queries
//! ([`sql`]), a migration runner and test databases.
//!
//! PostgreSQL is the only database (DECISIONS.md, v0.8: SQLite removed), so
//! there is one SQL dialect and one code path. Feature crates declare their
//! statements with [`statements!`] and run them on a [`Db`], a [`Tx`] or a
//! [`Conn`]; they never take connections from the pool themselves, so
//! every query gets the outage handling of [`health`].
//!
//! The database URL comes from `ENGINE_DATABASE_URL` or, failing that,
//! `[database] url` in `site.toml` (see [`DbConfig`]).

pub mod accounts;
pub mod config;
pub mod failover;
pub mod health;
pub mod leader;
pub mod migrate;
pub mod pooler;
pub mod pools;
pub mod privacy;
pub mod records;
pub mod refs;
pub mod roles;
pub mod scope;
#[doc(hidden)]
pub mod share;
pub mod share_format;
pub mod sleep;
pub mod sql;
pub mod sync_format;
pub mod testing;
mod time;

use std::sync::Arc;

use anyhow::{Context, Result};

pub use config::{Databases, DbConfig};
pub use health::Health;
pub use migrate::Migration;
pub use pools::Pools;
pub use scope::Scope;
pub use sql::{Arg, Col, Conn, Exec, FromRow, Query, Row, Sql, Tx, query};
pub use time::Timestamp;

/// A connection pool to the site's PostgreSQL database.
#[derive(Clone, Debug)]
pub struct Db {
    pub(crate) pool: sqlx::PgPool,
    /// Reachability (restarts, outages): see [`health`].
    health: Arc<Health>,
    /// Tells pools apart (clones share it), for [`Db::pinned`].
    pub(crate) id: u64,
    /// What a feature crate attached to this pool for its life
    /// ([`Db::attach`]): the site's model lifecycle.
    ext: Arc<Extension>,
    /// Each compartment's share of the pool ([`share`]).
    pub(crate) shares: Arc<share::Shares>,
    /// The primary's hosts; the pool follows a failover ([`failover`]).
    target: Arc<failover::Target>,
    /// Where `LISTEN` and the publish lock connect (`direct_url`, else
    /// the same as `target`).
    direct: Arc<failover::Target>,
    /// Read replicas (none unless `replica_urls` is set).
    replicas: Arc<failover::Replicas>,
}

/// The slot behind [`Db::attach`].
#[derive(Default)]
struct Extension(std::sync::OnceLock<Arc<dyn std::any::Any + Send + Sync>>);

impl std::fmt::Debug for Extension {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.get().is_some() {
            "Extension(set)"
        } else {
            "Extension(empty)"
        })
    }
}

/// Whether the database server takes a connection now: one attempt, at
/// most 2 s, no pool. `Ok(false)`: unreachable for now (refused, timed out,
/// no such host, starting up or shutting down), worth trying again;
/// `Err`: it answered and refused (password, no such database), which
/// waiting will not change.
pub async fn reachable(cfg: &DbConfig) -> Result<bool> {
    use sqlx::Connection as _;
    let (cands, rw) = cfg.candidates()?;
    let target = failover::Target::new(cands, rw);
    match target.connect(std::time::Duration::from_secs(2)).await {
        Ok(c) => {
            let _ = c.close().await;
            Ok(true)
        }
        Err(sqlx::Error::Io(_)) => Ok(false),
        Err(e) if health::disconnect(&e).is_some() => Ok(false),
        Err(e) => {
            Err(anyhow::Error::from(e).context(format!("connecting to {}", cfg.redacted_url())))
        }
    }
}

impl Db {
    /// Run `f`, a synchronous piece of work on this thread that blocks on
    /// queries (a page render), with all of its queries through this `Db`
    /// on one pooled connection: taken at its first query and returned
    /// when `f` ends, instead of one checkout per query.
    ///
    /// sqlx checks a connection with a round trip each time it goes back to
    /// the pool, so a page of five queries cost five extra round trips (ten
    /// with the check on checkout); pinned, it costs one. Queries `f` runs
    /// concurrently get a connection of their own, as before. Transactions
    /// always take their own connection.
    pub fn pinned<R>(&self, f: impl FnOnce() -> R) -> R {
        pin::run(self.id, f)
    }

    /// Like [`Db::pinned`], and for a signed-out visitor's page
    /// (`anonymous`) the reads go to a read replica that is caught up
    /// ([`failover::Replicas::pick`]), until the first statement that
    /// writes; that one and everything after it run on the primary.
    /// Transactions and held connections ([`Db::acquire`]) always use the
    /// primary. Without replicas this is [`Db::pinned`].
    pub fn pinned_read<R>(&self, anonymous: bool, f: impl FnOnce() -> R) -> R {
        match self.replicas.pick().filter(|_| anonymous) {
            // What it renders may predate the last eviction: not cached.
            Some(r) => pin::run_read(self.id, r.clone(), || {
                engine_core::fragments::from_replica(f)
            }),
            None => pin::run(self.id, f),
        }
    }

    /// Connect using a site's database settings.
    pub async fn connect(cfg: &DbConfig) -> Result<Db> {
        let opts = |o: sqlx::postgres::PgConnectOptions| {
            // Prepared statements are kept per connection (sqlx's statement
            // cache). The engine has a few hundred distinct statements (the
            // catalogue plus per-type SQL), more than sqlx's default of 100,
            // so a busy connection would keep re-preparing them. Behind
            // PgBouncer in transaction mode they are protocol-level
            // statements the pooler tracks (`max_prepared_statements`,
            // PgBouncer 1.21 or later), never SQL `PREPARE`.
            o.statement_cache_capacity(512)
                // This process's sessions, told apart from others' (a
                // backup, a migration) before a sleeping database is
                // stopped (`sleep`).
                .application_name(&format!("hammerwright-engine-{}", std::process::id()))
        };
        let target_of = |url: &str| -> Result<Arc<failover::Target>> {
            let (cands, rw) = DbConfig::candidates_of(url)?;
            Ok(Arc::new(failover::Target::new(
                cands.into_iter().map(opts).collect(),
                rw,
            )))
        };
        let target = target_of(&cfg.url)?;
        let direct = match &cfg.direct_url {
            Some(u) if u != &cfg.url => target_of(u)?,
            _ => target.clone(),
        };
        if target.searches() {
            // Find the primary before the pool's first connection.
            let c = target
                .connect(std::time::Duration::from_secs(5))
                .await
                .with_context(|| format!("connecting to {}", cfg.redacted_url()))?;
            use sqlx::Connection as _;
            let _ = c.close().await;
        }
        let mut db = Self::pool_on(cfg, target.clone(), 1)
            .await
            .with_context(|| format!("connecting to {}", cfg.redacted_url()))?;
        db.direct = direct;
        if !cfg.replica_urls.is_empty() {
            let mut list = Vec::new();
            for u in &cfg.replica_urls {
                let t = target_of(u)?;
                let name = t.current_host();
                // Connected lazily: a replica that is down at start is
                // left out until it answers, not an error.
                let mut r = Self::pool_on(cfg, t, 0).await?;
                r.ext = db.ext.clone();
                list.push((r, name));
            }
            let replicas = Arc::new(failover::Replicas::new(list));
            // Checked once before the first request, then every second.
            replicas.check(cfg.replica_max_lag).await;
            failover::Replicas::guard(Arc::downgrade(&replicas), cfg.replica_max_lag);
            db.replicas = replicas;
        }
        Ok(db)
    }

    /// The pool on `target` (`min` connections opened now; 0: lazily).
    async fn pool_on(cfg: &DbConfig, target: Arc<failover::Target>, min: u32) -> Result<Db> {
        // sqlx checks a connection with a round trip when it goes back to
        // the pool; checking it again on every checkout too (its default)
        // doubled that. Only a connection idle long enough for the server or
        // a firewall to have dropped it, or idle since before a connection
        // was seen to break (a database restart), is checked before use. A
        // connection opened before a failover is dropped.
        let health = Arc::new(Health::new(Some(target.clone())));
        let (h, t) = (health.clone(), target.clone());
        let options = sqlx::postgres::PgPoolOptions::new()
            .max_connections(cfg.max_connections)
            .min_connections(min)
            .acquire_timeout(std::time::Duration::from_secs(10))
            .test_before_acquire(false)
            .before_acquire(move |conn, meta| {
                let stale = t.stale(meta.age);
                let check = meta.idle_for >= IDLE_CHECK || h.idle_across_break(meta.idle_for);
                Box::pin(async move {
                    if stale {
                        return Ok(false);
                    }
                    if check {
                        use sqlx::Connection as _;
                        conn.ping().await?;
                    }
                    Ok(true)
                })
            });
        let pool = if min == 0 {
            options.connect_lazy_with(target.current())
        } else {
            options.connect_with(target.current()).await?
        };
        target.register(&pool);
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Ok(Db {
            pool,
            health,
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ext: Arc::default(),
            shares: Arc::new(share::Shares::new(cfg.max_connections)),
            direct: target.clone(),
            target,
            replicas: Arc::default(),
        })
    }

    /// Whether this process has reached a writable primary since it last
    /// failed to: what the shared pool's target knows, or `direct_url`'s
    /// when only that one asks for a writable server (a pooler in front).
    pub fn primary(&self) -> failover::Primary {
        if self.target.read_write() {
            self.target.primary()
        } else {
            self.direct.primary()
        }
    }

    /// The primary's hosts and which is current ([`failover`]).
    pub fn target(&self) -> &Arc<failover::Target> {
        &self.target
    }

    /// Where `LISTEN` and the publish lock connect: `direct_url`, else the
    /// primary ([`failover`]).
    pub fn direct(&self) -> &Arc<failover::Target> {
        &self.direct
    }

    /// The read replicas (empty unless `replica_urls` is set).
    pub fn replicas(&self) -> &failover::Replicas {
        &self.replicas
    }

    /// Attach a value to this pool and its clones, once: the site's model
    /// lifecycle (`engine-lifecycle`), so every store made from this `Db`
    /// (admin, API, console, jobs, tests) sees the same hooks without
    /// passing them around. `false` if something was attached already.
    /// Reading it back ([`Db::attached`]) is one atomic load.
    pub fn attach(&self, v: Arc<dyn std::any::Any + Send + Sync>) -> bool {
        self.ext.0.set(v).is_ok()
    }

    /// What [`Db::attach`] attached, if anything.
    pub fn attached(&self) -> Option<&Arc<dyn std::any::Any + Send + Sync>> {
        self.ext.0.get()
    }

    /// Whether the database can be reached ([`health`]).
    pub fn health(&self) -> &Arc<Health> {
        &self.health
    }

    /// The most connections the pool opens.
    pub fn max_connections(&self) -> u32 {
        self.pool.options().get_max_connections()
    }

    /// Connections open now, and of those in use (for the control room's
    /// gauges).
    pub fn connections(&self) -> (u32, u32) {
        let open = self.pool.size();
        (open, open.saturating_sub(self.pool.num_idle() as u32))
    }

    /// Connections of compartment `c`'s share free now (`share`).
    pub fn share_available(&self, c: engine_core::compartments::Compartment) -> usize {
        self.shares.available(c)
    }

    /// The sqlx pool, for tests and tools that inspect it. Engine code runs
    /// its queries through [`Query`], which handles outages.
    pub fn pool(&self) -> &sqlx::PgPool {
        &self.pool
    }

    /// A `LISTEN` connection on a pool of its own.
    ///
    /// `PgListener::connect_with(&pool)` keeps one connection of the shared
    /// pool for as long as it listens. The publisher and the job workers
    /// each listen for the life of `engine serve`, so two of the pool's
    /// connections (five by default) were never available to requests,
    /// renders and jobs; under load everything else queued for the rest and
    /// a publish could wait for seconds. The listener's own one-connection
    /// pool (same settings, reconnected by sqlx when it drops) leaves the
    /// shared pool whole.
    ///
    /// It connects through `direct_url` when one is set (a pooler in
    /// transaction mode can't keep a `LISTEN`), and follows a failover
    /// like the shared pool.
    pub async fn pg_listener(&self) -> Result<sqlx::postgres::PgListener, sqlx::Error> {
        let own = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .min_connections(0)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_lazy_with(self.direct.current());
        self.direct.register(&own);
        sqlx::postgres::PgListener::connect_with(&own).await
    }

    /// A pool of `n` connections of its own to the same database, kept
    /// open (`min_connections`), for the control room alone
    /// (DECISIONS.md, "The control room"): the site's pool can be
    /// exhausted by a flood or a stuck feature, this one cannot. It shares
    /// this pool's reachability ([`Db::health`]) and attachments; work on
    /// it runs in no compartment, so it takes no share. Call it inside the
    /// runtime that should drive its connections.
    pub fn reserved(&self, n: u32) -> Db {
        let n = n.max(1);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(n)
            .min_connections(n)
            .acquire_timeout(std::time::Duration::from_secs(5))
            .test_before_acquire(true)
            .connect_lazy_with(self.target.current());
        self.target.register(&pool);
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 32);
        Db {
            pool,
            health: self.health.clone(),
            id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ext: self.ext.clone(),
            shares: Arc::new(share::Shares::new(n)),
            target: self.target.clone(),
            direct: self.direct.clone(),
            replicas: Arc::default(),
        }
    }

    /// Start a transaction.
    pub async fn begin(&self) -> Result<Tx, sqlx::Error> {
        Tx::begin(self, None).await
    }

    /// Start a transaction keyed for row-level security: `scope`'s
    /// settings are `SET LOCAL` in the `BEGIN`'s own round trip
    /// ([`scope`]). Every read or write of an organisation's rows goes
    /// through one.
    pub async fn begin_scoped(&self, scope: Scope) -> Result<Tx, sqlx::Error> {
        Tx::begin(self, Some(&scope.begin_sql())).await
    }

    /// Start a transaction whose commit does not wait for the write-ahead
    /// log to reach the disk (`SET LOCAL synchronous_commit = off`). Only
    /// for bookkeeping that can be redone: a server crash may lose its last
    /// fraction of a second, never corrupt anything. Job heartbeats, claims
    /// and results use it; content saves, revisions, accounts and orders
    /// never do.
    pub async fn begin_relaxed(&self) -> Result<Tx, sqlx::Error> {
        let mut tx = Tx::begin(self, None).await?;
        crate::query("SET LOCAL synchronous_commit = off")
            .execute(&mut tx)
            .await?;
        Ok(tx)
    }

    /// Hold one connection.
    pub async fn acquire(&self) -> Result<Conn, sqlx::Error> {
        Conn::acquire(self).await
    }

    pub async fn close(&self) {
        self.pool.close().await
    }
}

/// A pooled connection idle at least this long is checked with a round
/// trip before it is handed out.
const IDLE_CHECK: std::time::Duration = std::time::Duration::from_secs(30);

/// The connection [`Db::pinned`] holds for the work on this thread.
pub(crate) mod pin {
    use std::cell::RefCell;

    type PgConn = crate::share::Checked;

    /// The pinned `Db`'s id; between queries, its connection; and inside
    /// [`crate::Db::pinned_read`], the replica reads come from (then the
    /// held connection is the replica's) until the first write.
    struct Slot {
        id: u64,
        held: Option<PgConn>,
        reader: Option<crate::Db>,
    }

    thread_local! {
        static PIN: RefCell<Option<Slot>> = const { RefCell::new(None) };
    }

    /// Inside [`crate::Db::pinned`] for `db`: the held connection, if any
    /// (the caller gives it back with [`put`]). `None` when not pinned.
    pub(crate) fn take(db: u64) -> Option<Option<PgConn>> {
        PIN.with(|p| match &mut *p.borrow_mut() {
            Some(s) if s.id == db => Some(s.held.take()),
            _ => None,
        })
    }

    /// The replica the pinned work on `db` reads from, if any.
    pub(crate) fn reader(db: u64) -> Option<crate::Db> {
        PIN.with(|p| match &*p.borrow() {
            Some(s) if s.id == db => s.reader.clone(),
            _ => None,
        })
    }

    /// From now on the pinned work on `db` runs on the primary (a write,
    /// or the replica failed): the replica's held connection goes back.
    pub(crate) fn to_primary(db: u64) {
        let back = PIN.with(|p| match &mut *p.borrow_mut() {
            Some(s) if s.id == db && s.reader.is_some() => {
                s.reader = None;
                s.held.take()
            }
            _ => None,
        });
        drop(back);
    }

    /// Give the connection back for the next query (or, if another query
    /// running at the same time already did, to the pool).
    pub(crate) fn put(db: u64, conn: PgConn) {
        let spare = PIN.with(|p| match &mut *p.borrow_mut() {
            Some(s) if s.id == db && s.held.is_none() => {
                s.held = Some(conn);
                None
            }
            _ => Some(conn),
        });
        drop(spare);
    }

    /// Restores the previous state even if the work panics.
    struct Guard(Option<Option<Slot>>);

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(prev) = self.0.take() {
                let mine = PIN.with(|p| p.replace(prev));
                // Back to the pool (outside the borrow).
                drop(mine);
            }
        }
    }

    pub(crate) fn run<R>(db: u64, f: impl FnOnce() -> R) -> R {
        enter(db, None, f)
    }

    pub(crate) fn run_read<R>(db: u64, reader: crate::Db, f: impl FnOnce() -> R) -> R {
        enter(db, Some(reader), f)
    }

    fn enter<R>(db: u64, reader: Option<crate::Db>, f: impl FnOnce() -> R) -> R {
        let slot = Slot {
            id: db,
            held: None,
            reader,
        };
        let prev = PIN.with(|p| p.replace(Some(slot)));
        let _guard = Guard(Some(prev));
        f()
    }
}

/// The message of a trigger's refusal to delete something under a legal
/// hold (SQLSTATE `HW001`, `lifecycle/0007_legal_holds`), if `e` is one.
pub fn hold_refusal(e: &sqlx::Error) -> Option<String> {
    let d = e.as_database_error()?;
    (d.code().as_deref() == Some("HW001")).then(|| d.message().to_string())
}
