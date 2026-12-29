//! Queries.
//!
//! Every query on the engine's own tables is a [`Sql`] statement declared
//! with [`statements!`](crate::statements): a name and one PostgreSQL text.
//! Values are bound as [`Arg`]s and rows are decoded with
//! `#[derive(sqlx::FromRow)]` structs, tuples, or the dynamic [`Row`].
//! Queries run on a [`Db`] (the pool, with retries after a broken
//! connection and fail-fast outages, see [`crate::health`]), a [`Tx`] or a
//! held [`Conn`].
//!
//! Each crate lists its statements in a `sql` module; the catalogue test
//! (`crates/engine-cli/tests/queries.rs`) prepares every one of them
//! against a fully migrated database, so a typo in a column name fails a
//! test in seconds instead of at run time. That replaces sqlx's
//! compile-time checking (`query!`), which needs a database at build time;
//! see DECISIONS.md.
//!
//! Queries whose SQL is only known at run time (the per-site
//! `content_<type>` tables) use [`query`] with a `String`.

use std::borrow::Cow;

use crate::{Db, Timestamp};

/// A statement on the engine's own tables.
#[derive(Debug)]
pub struct Sql {
    /// `crate::module::NAME`, for messages and the catalogue test.
    pub name: &'static str,
    pub text: &'static str,
}

impl Sql {
    #[doc(hidden)]
    pub const fn new(name: &'static str, text: &'static str) -> Sql {
        Sql { name, text }
    }

    /// Start a query with this statement.
    #[track_caller]
    pub fn q(&'static self) -> Query<'static> {
        Query {
            text: Cow::Borrowed(self.text),
            args: Vec::new(),
            name: Some(Cow::Borrowed(self.name)),
            caller: std::panic::Location::caller(),
        }
    }

    /// Start a query with this statement and its first argument.
    #[track_caller]
    pub fn bind(&'static self, a: impl Into<Arg>) -> Query<'static> {
        self.q().bind(a)
    }
}

/// Declare statements: `NAME = "sql";`. Also defines
/// `pub static ALL: &[&Sql]`, the module's catalogue.
#[macro_export]
macro_rules! statements {
    ($( $(#[$m:meta])* $name:ident = $text:literal ; )*) => {
        $(
            $(#[$m])*
            pub static $name: $crate::sql::Sql =
                $crate::sql::Sql::new(concat!(module_path!(), "::", stringify!($name)), $text);
        )*
        /// Every statement of this module (for the catalogue test).
        pub static ALL: &[&$crate::sql::Sql] = &[$( &$name ),*];
    };
}

/// A bound value. Every variant carries an `Option` so a SQL `NULL` keeps
/// its type (PostgreSQL types parameters when preparing).
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    I64(Option<i64>),
    I32(Option<i32>),
    F64(Option<f64>),
    Bool(Option<bool>),
    Text(Option<String>),
    Bytes(Option<Vec<u8>>),
    /// `jsonb`.
    Json(Option<serde_json::Value>),
    /// `timestamptz`.
    Time(Option<Timestamp>),
    /// `bigint[]` (`= ANY($n)`, `unnest($n)`).
    I64s(Vec<i64>),
    /// `text[]`.
    Texts(Vec<String>),
    /// `bytea[]`.
    Byteas(Vec<Vec<u8>>),
}

macro_rules! arg_from {
    ($t:ty, $v:ident) => {
        impl From<$t> for Arg {
            fn from(x: $t) -> Arg {
                Arg::$v(Some(x.into()))
            }
        }
        impl From<Option<$t>> for Arg {
            fn from(x: Option<$t>) -> Arg {
                Arg::$v(x.map(Into::into))
            }
        }
    };
}
arg_from!(i64, I64);
arg_from!(i32, I32);
arg_from!(f64, F64);
arg_from!(bool, Bool);
arg_from!(String, Text);
arg_from!(Vec<u8>, Bytes);
arg_from!(serde_json::Value, Json);
arg_from!(Timestamp, Time);

impl From<u32> for Arg {
    fn from(x: u32) -> Arg {
        Arg::I64(Some(x.into()))
    }
}
impl From<&str> for Arg {
    fn from(x: &str) -> Arg {
        Arg::Text(Some(x.to_string()))
    }
}
impl From<Option<&str>> for Arg {
    fn from(x: Option<&str>) -> Arg {
        Arg::Text(x.map(str::to_string))
    }
}
impl From<&String> for Arg {
    fn from(x: &String) -> Arg {
        Arg::Text(Some(x.clone()))
    }
}
impl From<&[u8]> for Arg {
    fn from(x: &[u8]) -> Arg {
        Arg::Bytes(Some(x.to_vec()))
    }
}
impl From<&Vec<u8>> for Arg {
    fn from(x: &Vec<u8>) -> Arg {
        Arg::Bytes(Some(x.clone()))
    }
}
impl From<&serde_json::Value> for Arg {
    fn from(x: &serde_json::Value) -> Arg {
        Arg::Json(Some(x.clone()))
    }
}
impl From<&[i64]> for Arg {
    fn from(x: &[i64]) -> Arg {
        Arg::I64s(x.to_vec())
    }
}
impl From<Vec<i64>> for Arg {
    fn from(x: Vec<i64>) -> Arg {
        Arg::I64s(x)
    }
}
impl From<&[String]> for Arg {
    fn from(x: &[String]) -> Arg {
        Arg::Texts(x.to_vec())
    }
}
impl From<Vec<Vec<u8>>> for Arg {
    fn from(x: Vec<Vec<u8>>) -> Arg {
        Arg::Byteas(x)
    }
}
impl From<Vec<String>> for Arg {
    fn from(x: Vec<String>) -> Arg {
        Arg::Texts(x)
    }
}

/// A query with its arguments, ready to run on a [`Db`], [`Tx`] or
/// [`Conn`].
pub struct Query<'a> {
    text: Cow<'a, str>,
    args: Vec<Arg>,
    /// For `engine dev`'s query log: the statement's catalogue name (or
    /// what ran it) and where in Rust the query was made.
    name: Option<Cow<'static, str>>,
    caller: &'static std::panic::Location<'static>,
}

/// A query whose SQL is built at run time.
#[track_caller]
pub fn query<'a>(sql: impl Into<Cow<'a, str>>) -> Query<'a> {
    Query {
        text: sql.into(),
        args: Vec::new(),
        name: None,
        caller: std::panic::Location::caller(),
    }
}

// ----- engine dev's query log ------------------------------------------------

/// A query being timed for `engine dev` (`None` otherwise: one atomic load,
/// nothing else, see `engine_core::dev`).
struct Timed {
    log: std::sync::Arc<engine_core::dev::RequestLog>,
    sql: String,
    name: Option<Cow<'static, str>>,
    caller: &'static std::panic::Location<'static>,
    start: std::time::Instant,
}

fn timed(q: &Query<'_>) -> Option<Timed> {
    let log = engine_core::dev::current()?;
    Some(Timed {
        log,
        sql: q.text.to_string(),
        name: q.name.clone(),
        caller: q.caller,
        start: std::time::Instant::now(),
    })
}

fn done<T>(t: Option<Timed>, r: &Result<T, sqlx::Error>, rows: impl FnOnce(&T) -> u64) {
    if let Some(t) = t {
        t.log.record(engine_core::dev::QueryRecord {
            sql: t.sql,
            name: t.name,
            caller: Some(t.caller),
            duration: t.start.elapsed(),
            rows: r.as_ref().ok().map(rows),
            error: r.as_ref().err().map(|e| e.to_string()),
        });
    }
}

// ----- decoding --------------------------------------------------------------

/// A row type (derive `sqlx::FromRow`).
pub trait FromRow: for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> + Send + Unpin {}
impl<T: for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> + Send + Unpin> FromRow for T {}

/// A column type.
pub trait Col:
    for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin
{
}
impl<T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin> Col
    for T
{
}

/// A row whose columns are only known at run time.
pub struct Row(sqlx::postgres::PgRow);

impl Row {
    /// The column `name`, decoded as `T`.
    pub fn get<T: Col>(&self, name: &str) -> Result<T, sqlx::Error> {
        use sqlx::Row as _;
        self.0.try_get(name)
    }
}

// ----- executors -------------------------------------------------------------

/// What a query runs on: the pool ([`Db`]), a transaction ([`Tx`]) or a
/// held connection ([`Conn`]).
pub trait Exec: Send {
    #[doc(hidden)]
    fn ex(&mut self) -> Ex<'_>;
}

#[doc(hidden)]
pub enum Ex<'a> {
    /// The pool, the id of its [`Db`] (for [`Db::pinned`]), its health and
    /// the compartments' shares.
    Pool(
        &'a sqlx::PgPool,
        u64,
        &'a std::sync::Arc<crate::Health>,
        &'a crate::share::Shares,
    ),
    /// A transaction's connection.
    Conn(
        &'a mut sqlx::PgConnection,
        &'a std::sync::Arc<crate::Health>,
    ),
    /// A held [`Conn`]: its connection (replaced when it breaks), pool
    /// and health.
    Held(
        &'a mut Option<crate::share::Checked>,
        &'a sqlx::PgPool,
        &'a std::sync::Arc<crate::Health>,
        &'a crate::share::Shares,
        Route<'a>,
    ),
}

/// Where a held [`Conn`] reads: a replica inside [`Db::pinned_read`] until
/// a statement that may write ([`crate::health::replica_safe`]), then the
/// primary for good (for the rest of the pinned work too).
pub struct Route<'a> {
    replica: &'a mut Option<Db>,
    pinned: Option<u64>,
}

impl Route<'_> {
    /// Before running `text` on the held slot: the pool to check a
    /// connection out of when the slot is empty (`None`: the primary's).
    fn before(&mut self, text: &str, slot: &mut Option<crate::share::Checked>) -> Option<Db> {
        if self.replica.is_some() && !crate::health::replica_safe(text) {
            self.leave(slot);
        }
        self.replica.clone()
    }

    /// From now on on the primary: the replica's connection goes back.
    fn leave(&mut self, slot: &mut Option<crate::share::Checked>) {
        if self.replica.take().is_some() {
            drop(slot.take());
            if let Some(id) = self.pinned {
                crate::pin::to_primary(id);
            }
        }
    }
}

impl Exec for &Db {
    fn ex(&mut self) -> Ex<'_> {
        Ex::Pool(&self.pool, self.id, &self.health, &self.shares)
    }
}

/// How long a checkout may wait before one probe asks whether the server is
/// there at all: sqlx retries a refused connection until the pool's 10 s
/// timeout, so a stopped database would hold every request that long.
const SLOW_CHECKOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// A pooled connection, failing fast (with [`crate::health::unavailable`])
/// when the database turns out to be unreachable instead of waiting for the
/// pool's timeout. With idle connections in the pool it is a plain
/// checkout (no timer); a checkout that fails, or one that has to open a
/// connection and takes longer than [`SLOW_CHECKOUT`], asks one probe
/// (shared, at most one per 250 ms), which marks the database down if it is.
pub(crate) async fn pg_checkout(
    p: &sqlx::PgPool,
    health: &std::sync::Arc<crate::Health>,
    shares: &crate::share::Shares,
) -> Result<crate::share::Checked, sqlx::Error> {
    let (c, share) = fail_fast(p, health, shares, Box::pin(p.acquire())).await?;
    Ok(crate::share::Checked::new(c, share))
}

/// Whether a query may go ahead: the database is up; or it was asleep and
/// this demand woke it (bounded by [`crate::sleep::WAKE_WAIT`]); or it was
/// marked down and this demand found it back (`Health::ask_again`: at most
/// one caller per 250 ms asks, the others fail at once). Background work
/// ([`crate::sleep::quietly`]) never wakes it or asks.
pub(crate) async fn usable(health: &std::sync::Arc<crate::Health>) -> bool {
    if !health.is_down() {
        return true;
    }
    if crate::sleep::is_quiet() {
        return false;
    }
    if health.is_asleep() {
        health.wait_awake(crate::sleep::WAKE_WAIT).await
    } else {
        Box::pin(health.ask_again()).await
    }
}

/// [`pg_checkout`] for anything that checks a connection out of `p` first
/// (`p.begin()`).
///
/// Work in a compartment (`engine_core::compartments::current`) first takes
/// a permit of its share of the pool ([`crate::share`]), returned with the
/// result to be held as long as the connection.
///
/// Callers pass `acquire` boxed and the probes here are boxed: inline,
/// they made every query's future (and so every caller's) about 11 KB
/// instead of 3 KB (DECISIONS.md, "Small query futures").
async fn fail_fast<T>(
    p: &sqlx::PgPool,
    health: &std::sync::Arc<crate::Health>,
    shares: &crate::share::Shares,
    acquire: impl std::future::Future<Output = Result<T, sqlx::Error>>,
) -> Result<(T, Option<crate::share::Permit>), sqlx::Error> {
    const PROBE_AT_MOST: std::time::Duration = std::time::Duration::from_millis(250);
    // Asleep (the host's watchdog): a demand wakes it and waits, bounded;
    // background work does not ([`crate::sleep::quietly`]).
    if !usable(health).await {
        return Err(crate::health::unavailable());
    }
    let scope = engine_core::compartments::current();
    let started = scope.as_ref().map(|_| std::time::Instant::now());
    let share = match &scope {
        Some(s) => crate::share::take(shares, s).await?,
        None => None,
    };
    if health.counting() && !crate::sleep::is_quiet() {
        health.note_use();
    }
    let r = if p.num_idle() > 0 {
        acquire.await
    } else {
        tokio::pin!(acquire);
        tokio::select! {
            r = &mut acquire => r,
            () = tokio::time::sleep(SLOW_CHECKOUT) => {
                if !Box::pin(health.check_recent(PROBE_AT_MOST)).await {
                    return Err(crate::health::unavailable());
                }
                acquire.await
            }
        }
    };
    if let (Some(s), Some(t0)) = (&scope, started) {
        s.registry.note_wait(t0.elapsed());
    }
    match r {
        Err(e) if crate::health::is_unavailable(&e) => {
            if !Box::pin(health.check_recent(PROBE_AT_MOST)).await {
                return Err(crate::health::unavailable());
            }
            Err(e)
        }
        r => r.map(|t| (t, share)),
    }
}

/// A transaction. Dropping it without [`Tx::commit`] rolls back.
pub struct Tx {
    inner: sqlx::Transaction<'static, sqlx::Postgres>,
    db: Db,
    /// Its compartment's share permit (after `inner`: given back once the
    /// connection is).
    _share: Option<crate::share::Permit>,
}

impl Tx {
    /// `BEGIN`, or `begin` (a `BEGIN` followed by `SET LOCAL`s in the same
    /// round trip: [`crate::Scope`]).
    pub(crate) async fn begin(db: &Db, begin: Option<&str>) -> Result<Tx, sqlx::Error> {
        // `BEGIN` on a broken connection changes nothing: start again on a
        // fresh one (`crate::health`).
        let mut tries = 0;
        let inner = loop {
            if !usable(&db.health).await {
                return Err(crate::health::unavailable());
            }
            let start = async {
                match begin {
                    Some(b) => db.pool.begin_with(sql_text(b)).await,
                    None => db.pool.begin().await,
                }
            };
            match fail_fast(&db.pool, &db.health, &db.shares, Box::pin(start)).await {
                Ok(t) => break t,
                Err(e) => {
                    if crate::health::disconnect(&e).is_none() {
                        return Err(e);
                    }
                    tries += 1;
                    if !db.health.recover(db.health.mark()).await {
                        return Err(crate::health::unavailable());
                    }
                    if tries >= 3 {
                        return Err(e);
                    }
                }
            }
        };
        let (inner, share) = inner;
        Ok(Tx {
            inner,
            db: db.clone(),
            _share: share,
        })
    }

    pub async fn commit(self) -> Result<(), sqlx::Error> {
        self.inner.commit().await
    }

    /// Key the rest of this transaction to organisation `org` (row-level
    /// security, [`crate::scope`]).
    pub async fn set_org(&mut self, org: i64) -> Result<(), sqlx::Error> {
        crate::scope::sql::SET_ORG
            .bind(org.to_string())
            .execute(&mut *self)
            .await?;
        Ok(())
    }

    /// Re-key this transaction to an account (its own rows under
    /// row-level security), like [`Tx::set_org`].
    pub async fn set_user(&mut self, user: i64) -> Result<(), sqlx::Error> {
        crate::scope::sql::SET_USER
            .bind(user.to_string())
            .execute(&mut *self)
            .await?;
        Ok(())
    }

    /// The connection itself, for `COPY`.
    pub(crate) fn conn(&mut self) -> &mut sqlx::PgConnection {
        &mut self.inner
    }

    /// The database this transaction belongs to.
    pub fn db(&self) -> &Db {
        &self.db
    }
}

impl Exec for &mut Tx {
    fn ex(&mut self) -> Ex<'_> {
        Ex::Conn(&mut self.inner, &self.db.health)
    }
}

/// A connection held from the pool (several queries on one connection
/// without a transaction).
pub struct Conn {
    /// `Some` until given back (or closed after it broke; the next query
    /// takes a fresh one).
    conn: Option<crate::share::Checked>,
    pool: sqlx::PgPool,
    health: std::sync::Arc<crate::Health>,
    shares: std::sync::Arc<crate::share::Shares>,
    /// Taken from [`Db::pinned`]'s slot (this `Db`'s id), given back on drop.
    pinned: Option<u64>,
    /// Inside [`Db::pinned_read`]: the replica it reads from ([`Route`]).
    replica: Option<Db>,
}

impl Conn {
    pub(crate) async fn acquire(db: &Db) -> Result<Conn, sqlx::Error> {
        if !usable(&db.health).await {
            return Err(crate::health::unavailable());
        }
        // Inside `Db::pinned_read` the held connection (or the next one
        // checked out) is the replica's until a statement writes.
        let replica = crate::pin::reader(db.id);
        let (c, pinned) = match crate::pin::take(db.id) {
            Some(c) => (c, Some(db.id)),
            None => (None, None),
        };
        let c = match (c, &replica) {
            (Some(c), _) => Some(c),
            (None, Some(rd)) => Some(pg_checkout(&rd.pool, &rd.health, &rd.shares).await?),
            (None, None) => Some(pg_checkout(&db.pool, &db.health, &db.shares).await?),
        };
        Ok(Conn {
            conn: c,
            pool: db.pool.clone(),
            health: db.health.clone(),
            shares: db.shares.clone(),
            pinned,
            replica,
        })
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if let (Some(id), Some(c)) = (self.pinned, self.conn.take()) {
            crate::pin::put(id, c);
        }
    }
}

impl Exec for &mut Conn {
    fn ex(&mut self) -> Ex<'_> {
        Ex::Held(
            &mut self.conn,
            &self.pool,
            &self.health,
            &self.shares,
            Route {
                replica: &mut self.replica,
                pinned: self.pinned,
            },
        )
    }
}

// ----- running ---------------------------------------------------------------

fn pg_args(args: &[Arg]) -> Result<sqlx::postgres::PgArguments, sqlx::Error> {
    use sqlx::Arguments as _;
    let mut a = sqlx::postgres::PgArguments::default();
    let e = |e| sqlx::Error::Encode(e);
    // By reference: the arguments stay for a retry (see `crate::health`).
    for v in args {
        match v {
            Arg::I64(x) => a.add(x).map_err(e)?,
            Arg::I32(x) => a.add(x).map_err(e)?,
            Arg::F64(x) => a.add(x).map_err(e)?,
            Arg::Bool(x) => a.add(x).map_err(e)?,
            Arg::Text(x) => a.add(x).map_err(e)?,
            Arg::Bytes(x) => a.add(x).map_err(e)?,
            Arg::Json(x) => a.add(x.as_ref().map(sqlx::types::Json)).map_err(e)?,
            Arg::Time(x) => a.add(x.as_ref().map(|t| t.0)).map_err(e)?,
            Arg::I64s(x) => a.add(x).map_err(e)?,
            Arg::Texts(x) => a.add(x).map_err(e)?,
            Arg::Byteas(x) => a.add(x).map_err(e)?,
        }
    }
    Ok(a)
}

/// sqlx 0.9 wants proof that query text is not built from user input. Ours
/// comes from the statement catalogue, or (content tables) is built with
/// validated, quoted identifiers and bound values only (DECISIONS.md, v0.2
/// and v0.5), so it is asserted safe here, in one place.
fn sql_text(text: &str) -> sqlx::AssertSqlSafe<String> {
    sqlx::AssertSqlSafe(text.to_owned())
}

/// Pins the error type of a query's future (for `?` inside it).
async fn typed<T>(
    f: impl std::future::Future<Output = Result<T, sqlx::Error>>,
) -> Result<T, sqlx::Error> {
    f.await
}

/// Run `$body` with `$q` bound to the sqlx query parts (text, arguments)
/// and `$x` to the connection.
macro_rules! dispatch {
    ($self:ident, $ex:ident, |$q:ident, $x:ident| $body:expr) => {{
        let mut ex = $ex;
        let ex = ex.ex();
        let Query { text, args, .. } = $self;
        match ex {
            // On the pool, a query whose connection turns out to be broken
            // (a database restart) runs again on a fresh one when that is
            // safe (`crate::health`).
            Ex::Pool(p, id, health, shares) => {
                let mut tries = 0;
                loop {
                    if !crate::sql::usable(health).await {
                        break Err(crate::health::unavailable());
                    }
                    let $q = (sql_text(&text), pg_args(&args)?);
                    // Inside `Db::pinned_read`: reads on the replica until
                    // the first write (`crate::failover`).
                    let reader = match crate::pin::reader(id) {
                        Some(_) if !crate::health::replica_safe(&text) => {
                            crate::pin::to_primary(id);
                            None
                        }
                        r => r,
                    };
                    let r = match crate::pin::take(id) {
                        // A connection of its own for this query (as sqlx
                        // would take), so a stopped server fails fast.
                        None => match pg_checkout(p, health, shares).await {
                            Err(e) => Err(e),
                            Ok(mut c) => {
                                let r = {
                                    let $x = &mut **c;
                                    typed(async move { $body }).await
                                };
                                if r.as_ref()
                                    .is_err_and(|e| crate::health::disconnect(e).is_some())
                                {
                                    c.close_on_drop();
                                }
                                r
                            }
                        },
                        // Inside `Db::pinned`: the render's one connection.
                        Some(held) => {
                            let c = match (held, &reader) {
                                (Some(c), _) => Ok(c),
                                (None, Some(rd)) => {
                                    pg_checkout(&rd.pool, &rd.health, &rd.shares).await
                                }
                                (None, None) => pg_checkout(p, health, shares).await,
                            };
                            match c {
                                Err(e) => Err(e),
                                Ok(mut c) => {
                                    let r = {
                                        let $x = &mut **c;
                                        typed(async move { $body }).await
                                    };
                                    if r.as_ref()
                                        .is_err_and(|e| crate::health::disconnect(e).is_some())
                                    {
                                        // Not given back: closed.
                                        c.close_on_drop();
                                    } else {
                                        crate::pin::put(id, c);
                                    }
                                    r
                                }
                            }
                        }
                    };
                    if reader.is_some() && r.is_err() {
                        // The replica failed this read (gone, or cancelled
                        // by its recovery): the rest on the primary, this
                        // read again there.
                        crate::pin::to_primary(id);
                        tries += 1;
                        if tries < 3 {
                            continue;
                        }
                    }
                    let kind = match &r {
                        Err(e) => crate::health::disconnect(e),
                        Ok(_) => None,
                    };
                    let Some(kind) = kind else { break r };
                    let seen = health.mark();
                    tries += 1;
                    if !health.recover(seen).await {
                        break Err(crate::health::unavailable());
                    }
                    let safe =
                        kind == crate::health::Disconnect::NotRun || crate::health::is_read(&text);
                    if !safe || tries >= 3 {
                        break r;
                    }
                }
            }
            // In a transaction nothing can be run again, but a broken
            // connection still tells the health state at once.
            Ex::Conn(c, health) => {
                let $q = (sql_text(&text), pg_args(&args)?);
                let $x = &mut *c;
                let r = typed(async move { $body }).await;
                if r.as_ref()
                    .is_err_and(|e| crate::health::disconnect(e).is_some())
                    && !health.recover(health.mark()).await
                {
                    return Err(crate::health::unavailable());
                }
                r
            }
            // A held connection that broke is closed and replaced, and the
            // query run again when that is safe (as on the pool).
            Ex::Held(slot, pool, health, shares, mut route) => {
                let mut tries = 0;
                loop {
                    if !crate::sql::usable(health).await {
                        break Err(crate::health::unavailable());
                    }
                    let $q = (sql_text(&text), pg_args(&args)?);
                    let reader = route.before(&text, slot);
                    if slot.is_none() {
                        *slot = Some(match &reader {
                            Some(rd) => pg_checkout(&rd.pool, &rd.health, &rd.shares).await?,
                            None => pg_checkout(pool, health, shares).await?,
                        });
                    }
                    let c = slot.as_mut().expect("just filled");
                    let r = {
                        let $x = &mut ***c;
                        typed(async move { $body }).await
                    };
                    if reader.is_some() && r.is_err() {
                        // The replica failed this read: the rest on the
                        // primary, this read again there.
                        route.leave(slot);
                        tries += 1;
                        if tries < 3 {
                            continue;
                        }
                    }
                    let kind = match &r {
                        Err(e) => crate::health::disconnect(e),
                        Ok(_) => None,
                    };
                    let Some(kind) = kind else { break r };
                    if let Some(mut c) = slot.take() {
                        c.close_on_drop();
                    }
                    tries += 1;
                    if !health.recover(health.mark()).await {
                        break Err(crate::health::unavailable());
                    }
                    let safe =
                        kind == crate::health::Disconnect::NotRun || crate::health::is_read(&text);
                    if !safe || tries >= 3 {
                        break r;
                    }
                }
            }
        }
    }};
}

impl<'a> Query<'a> {
    /// Add the next argument (`$1`, `$2`, ... in order).
    pub fn bind(mut self, a: impl Into<Arg>) -> Self {
        self.args.push(a.into());
        self
    }

    /// Add an argument in place (for queries built in a loop).
    pub fn push(&mut self, a: impl Into<Arg>) {
        self.args.push(a.into());
    }
}

impl Query<'_> {
    /// Name the query for `engine dev`'s query log (what ran it, when it
    /// is not a catalogue statement).
    pub fn named(mut self, name: impl Into<Cow<'static, str>>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Run a statement; returns the number of rows affected.
    pub async fn execute(self, ex: impl Exec) -> Result<u64, sqlx::Error> {
        let t = timed(&self);
        let r = dispatch!(self, ex, |q, x| {
            Ok(sqlx::query_with(q.0, q.1).execute(x).await?.rows_affected())
        });
        done(t, &r, |n| *n);
        r
    }

    pub async fn fetch_all<T: FromRow>(self, ex: impl Exec) -> Result<Vec<T>, sqlx::Error> {
        let t = timed(&self);
        let r = dispatch!(self, ex, |q, x| sqlx::query_as_with::<_, T, _>(q.0, q.1)
            .fetch_all(x)
            .await);
        done(t, &r, |v| v.len() as u64);
        r
    }

    pub async fn fetch_optional<T: FromRow>(self, ex: impl Exec) -> Result<Option<T>, sqlx::Error> {
        let t = timed(&self);
        let r = dispatch!(self, ex, |q, x| sqlx::query_as_with::<_, T, _>(q.0, q.1)
            .fetch_optional(x)
            .await);
        done(t, &r, |v| v.is_some() as u64);
        r
    }

    pub async fn fetch_one<T: FromRow>(self, ex: impl Exec) -> Result<T, sqlx::Error> {
        let t = timed(&self);
        let r = dispatch!(self, ex, |q, x| sqlx::query_as_with::<_, T, _>(q.0, q.1)
            .fetch_one(x)
            .await);
        done(t, &r, |_| 1);
        r
    }

    /// The first column of the one row.
    pub async fn scalar<T: Col>(self, ex: impl Exec) -> Result<T, sqlx::Error> {
        Ok(self.fetch_one::<(T,)>(ex).await?.0)
    }

    /// The first column of the row, if there is one.
    pub async fn scalar_opt<T: Col>(self, ex: impl Exec) -> Result<Option<T>, sqlx::Error> {
        Ok(self.fetch_optional::<(T,)>(ex).await?.map(|r| r.0))
    }

    /// The first column of every row.
    pub async fn scalars<T: Col>(self, ex: impl Exec) -> Result<Vec<T>, sqlx::Error> {
        Ok(self
            .fetch_all::<(T,)>(ex)
            .await?
            .into_iter()
            .map(|r| r.0)
            .collect())
    }

    /// Rows with columns decoded by name ([`Row::get`]).
    pub async fn rows(self, ex: impl Exec) -> Result<Vec<Row>, sqlx::Error> {
        let t = timed(&self);
        let r = dispatch!(self, ex, |q, x| {
            let rows = sqlx::query_with(q.0, q.1).fetch_all(x).await?;
            Ok(rows.into_iter().map(Row).collect())
        });
        done(t, &r, |v: &Vec<Row>| v.len() as u64);
        r
    }

    pub async fn row_opt(self, ex: impl Exec) -> Result<Option<Row>, sqlx::Error> {
        let t = timed(&self);
        let r = dispatch!(self, ex, |q, x| {
            let row = sqlx::query_with(q.0, q.1).fetch_optional(x).await?;
            Ok(row.map(Row))
        });
        done(t, &r, |v| v.is_some() as u64);
        r
    }
}

/// Run SQL text with several statements and no arguments (migrations,
/// test setup).
pub async fn raw(ex: impl Exec, sql: &str) -> Result<(), sqlx::Error> {
    let mut ex = ex;
    match ex.ex() {
        Ex::Pool(p, ..) => sqlx::raw_sql(sql_text(sql)).execute(p).await.map(|_| ()),
        Ex::Conn(c, _) => sqlx::raw_sql(sql_text(sql))
            .execute(&mut *c)
            .await
            .map(|_| ()),
        Ex::Held(slot, pool, health, shares, mut route) => {
            route.leave(slot);
            if slot.is_none() {
                *slot = Some(pg_checkout(pool, health, shares).await?);
            }
            sqlx::raw_sql(sql_text(sql))
                .execute(&mut ***slot.as_mut().expect("just filled"))
                .await
                .map(|_| ())
        }
    }
}

/// Prepare `sql` without running it: an error names what the database
/// refused (unknown table or column, syntax). Used by the catalogue test.
pub async fn check(db: &Db, sql: &str) -> Result<(), sqlx::Error> {
    use sqlx::{Executor as _, SqlSafeStr as _};
    db.pool
        .prepare(sql_text(sql).into_sql_str())
        .await
        .map(|_| ())
}

// ----- the console -------------------------------------------------------------

/// What one statement of console input gave: its columns and rows (values
/// as PostgreSQL prints them, `None` for `NULL`), or the rows it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Empty for a statement that returns no rows.
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub rows_affected: u64,
}

/// Run `engine console` input on a held connection, as `psql` does: the
/// simple query protocol (several statements allowed; every value in
/// PostgreSQL's text form, whatever its type), one [`Outcome`] per
/// statement. The connection keeps its session (`SET`, temporary tables,
/// an open transaction) between calls.
///
/// `read_only`: the input must be one statement (it is prepared first,
/// which PostgreSQL refuses for several), and it runs in a `READ ONLY`
/// transaction that is rolled back, so it cannot change data or end that
/// transaction early.
pub async fn console(
    conn: &mut Conn,
    sql: &str,
    read_only: bool,
) -> Result<Vec<Outcome>, sqlx::Error> {
    use sqlx::{Executor as _, Row as _, SqlSafeStr as _, ValueRef as _};
    if conn.conn.is_none() {
        conn.conn = Some(pg_checkout(&conn.pool, &conn.health, &conn.shares).await?);
    }
    let c = &mut ***conn.conn.as_mut().expect("just filled");
    let text = sql.trim().trim_end_matches(';').trim();
    if read_only {
        c.prepare(sql_text(text).into_sql_str()).await?;
        sqlx::raw_sql(sql_text("BEGIN READ ONLY"))
            .execute(&mut *c)
            .await?;
    }
    let mut out = Vec::new();
    let mut cur = Outcome {
        columns: Vec::new(),
        rows: Vec::new(),
        rows_affected: 0,
    };
    let result = {
        let stream = sqlx::raw_sql(sql_text(text)).fetch_many(&mut *c);
        let mut stream = std::pin::pin!(stream);
        loop {
            let next =
                std::future::poll_fn(|cx| futures_core::Stream::poll_next(stream.as_mut(), cx))
                    .await;
            match next {
                None => break Ok(()),
                Some(Err(e)) => break Err(e),
                Some(Ok(sqlx::Either::Left(done))) => {
                    cur.rows_affected = done.rows_affected();
                    out.push(std::mem::replace(
                        &mut cur,
                        Outcome {
                            columns: Vec::new(),
                            rows: Vec::new(),
                            rows_affected: 0,
                        },
                    ));
                }
                Some(Ok(sqlx::Either::Right(row))) => {
                    if cur.columns.is_empty() {
                        cur.columns = row
                            .columns()
                            .iter()
                            .map(|c| sqlx::Column::name(c).to_string())
                            .collect();
                    }
                    let mut values = Vec::with_capacity(row.len());
                    for i in 0..row.len() {
                        let v = row.try_get_raw(i)?;
                        values.push(if v.is_null() {
                            None
                        } else {
                            Some(
                                v.as_str()
                                    .map(str::to_string)
                                    .unwrap_or_else(|_| "(not text)".into()),
                            )
                        });
                    }
                    cur.rows.push(values);
                }
            }
        }
    };
    if read_only {
        let _ = sqlx::raw_sql(sql_text("ROLLBACK")).execute(&mut *c).await;
    }
    if result
        .as_ref()
        .is_err_and(|e| crate::health::disconnect(e).is_some())
        && let Some(mut c) = conn.conn.take()
    {
        c.close_on_drop();
    }
    result.map(|()| out)
}

#[cfg(test)]
mod future_size_tests {
    /// Every query's future holds a checkout, and every caller's future
    /// holds that: a test of sixty awaited auth calls overflowed the 2 MB
    /// test-thread stack when the checkout was 10 KB (unoptimised builds
    /// keep a stack slot per awaited future). The pool's `acquire` and the
    /// rare probe are boxed, so a checkout stays small.
    #[tokio::test]
    async fn a_checkout_future_stays_small() {
        let p = sqlx::PgPool::connect_lazy("postgres://x@127.0.0.1:1/x").unwrap();
        let health = std::sync::Arc::new(crate::Health::new(None));
        let shares = crate::share::Shares::new(4);
        let f = super::pg_checkout(&p, &health, &shares);
        let size = std::mem::size_of_val(&f);
        drop(f);
        assert!(size <= 1024, "pg_checkout future is {size} bytes");
    }
}
