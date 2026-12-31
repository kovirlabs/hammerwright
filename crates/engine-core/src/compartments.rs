//! Compartments: features that fail alone (DECISIONS.md, "Compartments:
//! the core").
//!
//! Serving published files is the heart of the engine and depends on
//! nothing here: those requests never pass through a compartment. Every
//! other feature (sign-in, pages rendered per request, editing, forms,
//! payments, search, live updates, the API, the site crate's handlers,
//! jobs, mail, webhooks) is a [`Compartment`] with:
//!
//! * **isolation:** a panic, an error or a deadline in its work ends that
//!   request or job only ([`guard`] for routes, the job workers for jobs);
//! * **bulkheads:** its own share of the database pool (engine-db takes a
//!   permit of the compartment the work runs in, see [`current`]), of the
//!   job workers, of the requests in flight (which bounds the memory it
//!   holds) and its own deadline, all sized from the machine;
//! * **a circuit breaker:** repeated failures mark it *degraded*; its routes
//!   then answer at once with a "temporarily unavailable" page (or JSON)
//!   and `Retry-After`; after a wait one trial request (or job) goes
//!   through, and its success brings the compartment back;
//! * **start degraded:** a compartment that cannot start is *off* with its
//!   reason ([`Registry::start_failed`]); a [`Starter`] retries it, and the
//!   engine and every other compartment start anyway;
//! * **priorities and shedding:** each compartment has a fixed
//!   [`Priority`]; under overload ([`Registry::spawn_monitor`]) the lowest
//!   priorities are refused first. Published files, and the control room's
//!   class ([`Priority::Top`]), are never shed.
//!
//! The [`Registry`] holds the state of one server's compartments. Its state
//! changes go to listeners ([`Registry::on_change`]): the audit log and the
//! health endpoint's file. [`Registry::switch_off`] and
//! [`Registry::switch_on`] are the levers the control room drives.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime};

use axum::Router;
use axum::extract::{Request, State as AxState};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// One feature that can fail on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum Compartment {
    /// The health endpoint.
    Health,
    /// Visitors' accounts: sign-in, registration, password reset
    /// (`/account/`).
    SignIn,
    /// Pages rendered for each request (`request` mode, signed-in visitors,
    /// query strings).
    Pages,
    /// The publisher: re-rendering pages when content changes, and pages
    /// rendered when their file is missing.
    Publish,
    /// Form posts (`/_engine/forms/`).
    Forms,
    /// The shop: cart, checkout and the payment provider's webhooks.
    Payments,
    /// Full-text search (`search()` in templates).
    Search,
    /// Live regions' event streams (`/_engine/live`).
    Realtime,
    /// The JSON API (`/api/`).
    Api,
    /// The site crate's own handlers (`App::route`).
    App,
    /// Content editing: the admin (`/admin/`).
    Editing,
    /// Background jobs (the site's own, cleanup, CDN purges).
    Jobs,
    /// Sending email (`mail.send` jobs).
    Mail,
    /// Outbound webhooks (`engine.webhook` jobs).
    Webhooks,
    /// Feeds, sitemaps and social-card images written beside the pages at
    /// publish: one failing never stops a publish, and keeps its last good
    /// copy.
    Sharing,
}

/// How many compartments there are.
pub const COUNT: usize = 15;

impl Compartment {
    /// Every compartment, in a fixed order (by priority, then name).
    pub const ALL: [Compartment; COUNT] = [
        Compartment::Health,
        Compartment::SignIn,
        Compartment::Pages,
        Compartment::Publish,
        Compartment::Forms,
        Compartment::Payments,
        Compartment::Search,
        Compartment::Realtime,
        Compartment::Api,
        Compartment::App,
        Compartment::Editing,
        Compartment::Jobs,
        Compartment::Mail,
        Compartment::Webhooks,
        Compartment::Sharing,
    ];

    fn index(self) -> usize {
        self as usize
    }

    /// Its name in health reports, logs and the audit log (`sign-in`).
    pub fn name(self) -> &'static str {
        match self {
            Compartment::Health => "health",
            Compartment::SignIn => "sign-in",
            Compartment::Pages => "pages",
            Compartment::Publish => "publish",
            Compartment::Forms => "forms",
            Compartment::Payments => "payments",
            Compartment::Search => "search",
            Compartment::Realtime => "realtime",
            Compartment::Api => "api",
            Compartment::App => "app",
            Compartment::Editing => "editing",
            Compartment::Jobs => "jobs",
            Compartment::Mail => "mail",
            Compartment::Webhooks => "webhooks",
            Compartment::Sharing => "sharing",
        }
    }

    /// The compartment named `name` ([`Compartment::name`]).
    pub fn from_name(name: &str) -> Option<Compartment> {
        Compartment::ALL.into_iter().find(|c| c.name() == name)
    }

    /// What a visitor is told is unavailable ("Signing in").
    pub fn label(self) -> &'static str {
        match self {
            Compartment::Health => "The health check",
            Compartment::SignIn => "Signing in",
            Compartment::Pages => "This page",
            Compartment::Publish => "This page",
            Compartment::Forms => "Sending this form",
            Compartment::Payments => "The shop",
            Compartment::Search => "Search",
            Compartment::Realtime => "Live updates",
            Compartment::Api => "The API",
            Compartment::App => "This page",
            Compartment::Editing => "Editing",
            Compartment::Jobs => "Background work",
            Compartment::Mail => "Sending email",
            Compartment::Webhooks => "Webhooks",
            Compartment::Sharing => "Feeds and social cards",
        }
    }

    /// Its fixed priority.
    pub fn priority(self) -> Priority {
        match self {
            Compartment::Health => Priority::Health,
            Compartment::SignIn => Priority::SignIn,
            Compartment::Pages
            | Compartment::Publish
            | Compartment::Forms
            | Compartment::Payments
            | Compartment::Search
            | Compartment::Realtime
            | Compartment::Api
            | Compartment::App => Priority::Pages,
            Compartment::Editing => Priority::Editing,
            Compartment::Jobs
            | Compartment::Mail
            | Compartment::Webhooks
            | Compartment::Sharing => Priority::Background,
        }
    }

    /// Whether its routes answer JSON (the "temporarily unavailable" answer
    /// is then JSON too).
    fn answers_json(self) -> bool {
        matches!(self, Compartment::Api | Compartment::Health)
    }

    /// The fraction of the database pool it may hold at once (in
    /// eighths): three quarters for the request pages and the site's
    /// handlers (most of a site's traffic; the rest stays for sign-in and
    /// the others), an eighth for the health check (it needs none in
    /// normal running), a quarter for every other.
    fn pool_eighths(self) -> u32 {
        match self {
            Compartment::Pages | Compartment::App => 6,
            Compartment::Health => 1,
            _ => 2,
        }
    }

    /// Its connections of a pool of `pool`: its fraction, at least one,
    /// rounded up.
    pub fn pool_share(self, pool: u32) -> u32 {
        (pool * self.pool_eighths())
            .div_ceil(8)
            .clamp(1, pool.max(1))
    }

    /// Its requests (or jobs) in flight at once, out of `total`
    /// ([`requests_in_flight`] for requests, the job workers for jobs): the same
    /// fraction as its pool share, at least one.
    pub fn work_share(self, total: usize) -> usize {
        (total * self.pool_eighths() as usize)
            .div_ceil(8)
            .clamp(1, total.max(1))
    }

    /// How long one request may take before it is ended (until the
    /// response starts: an event stream or a download then runs on). Jobs
    /// have `[jobs] timeout_seconds`.
    pub fn deadline(self) -> Duration {
        Duration::from_secs(match self {
            Compartment::Health => 5,
            Compartment::Search | Compartment::Realtime => 10,
            Compartment::SignIn => 15,
            Compartment::Editing => 120,
            _ => 30,
        })
    }

    /// The compartment a job of `kind` runs in.
    pub fn for_job(kind: &str) -> Compartment {
        if kind.starts_with("mail.") {
            Compartment::Mail
        } else if kind == "engine.webhook" || kind == "engine.audit-export" {
            // Both wait for someone else's server.
            Compartment::Webhooks
        } else if kind.starts_with("payments.") {
            Compartment::Payments
        } else {
            Compartment::Jobs
        }
    }
}

impl std::fmt::Display for Compartment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Fixed priorities, highest first. Under overload the lowest are refused
/// first; [`Priority::Top`] and [`Priority::Health`] never are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum Priority {
    /// Published files, and the control room (reserved for it: nothing
    /// else may take this class).
    Top = 0,
    Health = 1,
    /// Visitors signing in.
    SignIn = 2,
    /// Pages rendered per request, and the features visitors use on them.
    Pages = 3,
    /// Content editing.
    Editing = 4,
    /// Background jobs.
    Background = 5,
}

impl Priority {
    pub fn name(self) -> &'static str {
        match self {
            Priority::Top => "top",
            Priority::Health => "health",
            Priority::SignIn => "sign-in",
            Priority::Pages => "pages",
            Priority::Editing => "editing",
            Priority::Background => "background",
        }
    }

    /// The lowest shedding level that refuses this priority (`u8::MAX`:
    /// never).
    fn shed_at(self) -> u8 {
        match self {
            Priority::Top | Priority::Health => u8::MAX,
            p => 6 - p as u8,
        }
    }
}

/// The highest shedding level: everything but health and the top class is
/// refused.
pub const MAX_SHED: u8 = 4;

/// What a compartment is doing, as reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Up,
    /// Failing: its breaker is open (or it is being tried again).
    Degraded,
    /// Not running: it could not start, or an operator switched it off.
    Off,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Up => "up",
            State::Degraded => "degraded",
            State::Off => "off",
        }
    }
}

// Raw states (one atomic per compartment, read on every admission).
const ABSENT: u8 = 0;
const UP: u8 = 1;
const OPEN: u8 = 2;
const TRIAL: u8 = 3;
const OFF: u8 = 4;

fn public_state(raw: u8) -> State {
    match raw {
        UP => State::Up,
        OPEN | TRIAL => State::Degraded,
        _ => State::Off,
    }
}

/// When a breaker opens and how long it waits before a trial.
#[derive(Debug, Clone)]
pub struct BreakerConfig {
    /// Failures are counted over this long (two windows: this one and the
    /// last).
    pub window: Duration,
    /// At least this many failures in the window...
    pub min_failures: u32,
    /// ...and at least this share of its calls.
    pub failure_ratio: f64,
    /// The first wait before a trial; doubled after each failed trial...
    pub open_for: Duration,
    /// ...up to this.
    pub max_open_for: Duration,
    /// The first wait before a compartment that could not start is tried
    /// again; doubled after each failure up to `max_open_for`.
    pub start_retry: Duration,
    /// How long work waits for its share of the database pool before it
    /// fails (counted as a failure).
    pub share_wait: Duration,
}

impl Default for BreakerConfig {
    fn default() -> Self {
        BreakerConfig {
            window: Duration::from_secs(10),
            min_failures: 5,
            failure_ratio: 0.5,
            open_for: Duration::from_secs(5),
            max_open_for: Duration::from_secs(60),
            start_retry: Duration::from_secs(5),
            share_wait: Duration::from_secs(2),
        }
    }
}

/// A compartment's state change, for listeners ([`Registry::on_change`]).
#[derive(Debug, Clone)]
pub struct Change {
    pub compartment: Compartment,
    pub from: State,
    pub to: State,
    /// Why (a failure, the start error, "recovered", an operator's note).
    pub reason: String,
    /// Made by an operator ([`Registry::switch_off`] / `switch_on`).
    pub manual: bool,
}

/// Tries to start a compartment that could not start: `Ok` when it now
/// runs (its routes are mounted, its check passes), else the reason.
pub type Starter =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

type Listener = Arc<dyn Fn(&Change) + Send + Sync>;

/// A fault the fault-injection suite puts into a compartment (feature
/// `fault-injection`, debug builds only: never in a release binary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Fault {
    /// Its handlers and jobs panic.
    Panic = 1,
    /// Its database queries fail with an error.
    DbError = 2,
    /// Its handlers and jobs hang past their deadline.
    Timeout = 3,
    /// It cannot start (as with a missing key).
    Misconfig = 4,
    /// Its share of the database pool is used up.
    ExhaustPool = 5,
}

impl Fault {
    pub const ALL: [Fault; 5] = [
        Fault::Panic,
        Fault::DbError,
        Fault::Timeout,
        Fault::Misconfig,
        Fault::ExhaustPool,
    ];

    #[cfg(all(feature = "fault-injection", debug_assertions))]
    fn from_u8(v: u8) -> Option<Fault> {
        Fault::ALL.into_iter().find(|f| *f as u8 == v)
    }

    pub fn name(self) -> &'static str {
        match self {
            Fault::Panic => "panic",
            Fault::DbError => "database error",
            Fault::Timeout => "timeout",
            Fault::Misconfig => "misconfiguration",
            Fault::ExhaustPool => "exhausted pool",
        }
    }
}

struct Slot {
    state: AtomicU8,
    /// Requests or jobs running in it now.
    in_flight: AtomicUsize,
    /// Calls since the window began (successes only on the fast path).
    calls: AtomicU64,
    /// Its deadline, in milliseconds.
    deadline_ms: AtomicU64,
    #[cfg(all(feature = "fault-injection", debug_assertions))]
    fault: AtomicU8,
    inner: Mutex<SlotInner>,
}

struct SlotInner {
    window_start: Instant,
    failures: u32,
    prev_calls: u64,
    prev_failures: u32,
    open_until: Instant,
    open_for: Duration,
    reason: Option<String>,
    since: SystemTime,
    manual: bool,
    starter: Option<Starter>,
    next_start: Instant,
    start_tries: u32,
    /// An operator asked for it to be tried now ([`Registry::bring_back`]),
    /// whatever the hold says.
    forced: bool,
    /// Times its breaker opened, and failures, since the start.
    trips: u64,
    failures_total: u64,
}

impl Slot {
    fn new(c: Compartment, now: Instant) -> Slot {
        Slot {
            state: AtomicU8::new(ABSENT),
            in_flight: AtomicUsize::new(0),
            calls: AtomicU64::new(0),
            deadline_ms: AtomicU64::new(c.deadline().as_millis() as u64),
            #[cfg(all(feature = "fault-injection", debug_assertions))]
            fault: AtomicU8::new(0),
            inner: Mutex::new(SlotInner {
                window_start: now,
                failures: 0,
                prev_calls: 0,
                prev_failures: 0,
                open_until: now,
                open_for: Duration::ZERO,
                reason: None,
                since: SystemTime::now(),
                manual: false,
                starter: None,
                next_start: now,
                start_tries: 0,
                forced: false,
                trips: 0,
                failures_total: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SlotInner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Waits recorded since the monitor last looked: the shortest (a standing
/// queue: even the luckiest waited) and how many.
struct QueueGauge {
    min_us: AtomicU64,
    samples: AtomicU64,
}

/// Why work was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Its breaker is open (or a trial is out).
    Degraded,
    /// It is off.
    Off,
    /// Shed under overload.
    Shed,
    /// Its share of requests (or job workers) is in use.
    Busy,
}

impl Refusal {
    pub fn name(self) -> &'static str {
        match self {
            Refusal::Degraded => "degraded",
            Refusal::Off => "off",
            Refusal::Shed => "shed",
            Refusal::Busy => "busy",
        }
    }
}

/// Work refused: why, and when to try again.
#[derive(Debug, Clone, Copy)]
pub struct Refused {
    pub compartment: Compartment,
    pub why: Refusal,
    pub retry_after: Duration,
}

/// How a piece of work ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Success,
    /// Counts towards opening the breaker.
    Failure(String),
    /// Neither (a 4xx, a 503 that was not this compartment's doing).
    Neutral,
}

/// The shedding readings, for the health endpoint and the control room.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Pressure {
    /// What is refused now: 0 nothing, 1 background jobs, 2 also editing,
    /// 3 also pages rendered per request, 4 also sign-in.
    pub level: u8,
    /// A level set by hand ([`Registry::set_shed_floor`]): never lower.
    pub floor: u8,
    /// The shortest wait for a database connection or a render slot over
    /// the last interval, in milliseconds.
    pub queue_ms: f64,
    /// How late the runtime ran the monitor's tick, in milliseconds.
    pub lag_ms: f64,
    /// How far the host's supervisor holds this site back (0 to
    /// [`crate::supervisor::MAX_LEVEL`]; [`Registry::set_host_level`]).
    pub host: u8,
    /// Visitors' requests waiting for a place now ([`Registry::queue`]).
    pub waiting: usize,
}

/// The compartments of one server.
pub struct Registry {
    slots: [Slot; COUNT],
    cfg: RwLock<BreakerConfig>,
    listeners: RwLock<Vec<Listener>>,
    shed: AtomicU8,
    shed_floor: AtomicU8,
    /// The host supervisor's level for this site, and the visitors' queue
    /// it opens ([`Registry::queue`]).
    host: AtomicU8,
    gate: Gate,
    /// The last readings (f64 bits).
    queue_ms: AtomicU64,
    lag_ms: AtomicU64,
    queue: QueueGauge,
    /// The database pool's size, and the requests in flight the machine
    /// takes ([`requests_in_flight`]), the shares are sized from.
    pool: u32,
    requests: usize,
    workers: AtomicUsize,
    /// The operators' hold ([`Registry::set_hold`]): no automatic recovery.
    hold: AtomicBool,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry")
            .field("pool", &self.pool)
            .field("requests", &self.requests)
            .finish_non_exhaustive()
    }
}

/// The requests in flight the compartments' shares are fractions of: one
/// per 256 KiB of memory, 256 to 65536. A request waiting for a render
/// slot or a connection is a small task, not a thread, so this is far more
/// than the threads; it bounds what a stuck compartment can pile up.
pub fn requests_in_flight(r: crate::resources::Resources) -> usize {
    ((r.memory / (256 << 10)) as usize).clamp(256, 65536)
}

/// A standing queue this long (the shortest wait over an interval) is
/// overload.
pub const QUEUE_TARGET: Duration = Duration::from_millis(250);
/// The runtime running the monitor's tick this late, three times running,
/// is a starved runtime (background jobs are shed).
pub const LAG_TARGET: Duration = Duration::from_millis(250);
const TICK: Duration = Duration::from_millis(100);
/// Readings are judged over this many ticks.
const INTERVAL_TICKS: u32 = 5;
/// A level is held this long without overload before it is lowered by one.
const CALM_FOR: Duration = Duration::from_secs(2);
/// Held back by the host, a visitor's request waits this long for a place
/// before it is refused (`503`, `Retry-After`).
pub const HOST_QUEUE_WAIT: Duration = Duration::from_secs(2);
/// Held back by the host, at most this many times the places wait; more
/// are refused at once (the queue's memory stays bounded).
pub const HOST_QUEUE_DEPTH: usize = 4;
/// How often a site looks at the share the host supervisor published (the
/// supervisor looks every 2 s).
pub const HOST_LOOK: Duration = Duration::from_secs(2);
/// Held back by the host, visitors keep at least this many places.
pub const HOST_MIN_PLACES: usize = 2;

/// The visitors' queue while the host holds the site back.
#[derive(Default)]
struct Gate {
    in_flight: AtomicUsize,
    waiting: AtomicUsize,
    freed: tokio::sync::Notify,
}

/// A visitor's place while the host holds the site back: given back when
/// the request ends.
pub struct Place<'a>(&'a Gate);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
        self.0.freed.notify_one();
    }
}

struct Waiting<'a>(&'a Gate);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Registry {
    /// A registry for a server whose database pool has `pool` connections,
    /// with shares of `requests` in-flight requests and of `workers` job
    /// workers.
    pub fn new(pool: u32, requests: usize, workers: usize) -> Arc<Registry> {
        let now = Instant::now();
        Arc::new(Registry {
            slots: Compartment::ALL.map(|c| Slot::new(c, now)),
            cfg: RwLock::new(BreakerConfig::default()),
            listeners: RwLock::default(),
            shed: AtomicU8::new(0),
            shed_floor: AtomicU8::new(0),
            host: AtomicU8::new(0),
            gate: Gate::default(),
            queue_ms: AtomicU64::new(0),
            lag_ms: AtomicU64::new(0),
            queue: QueueGauge {
                min_us: AtomicU64::new(u64::MAX),
                samples: AtomicU64::new(0),
            },
            pool: pool.max(1),
            requests: requests.max(1),
            workers: AtomicUsize::new(workers.max(1)),
            hold: AtomicBool::new(false),
        })
    }

    /// A registry sized from this machine ([`requests_in_flight`], the job
    /// workers of [`crate::limits::current`]) and a pool of `pool`
    /// connections.
    pub fn for_machine(pool: u32) -> Arc<Registry> {
        let l = crate::limits::current();
        Registry::new(
            pool,
            requests_in_flight(crate::resources::get()),
            l.job_workers,
        )
    }

    fn slot(&self, c: Compartment) -> &Slot {
        &self.slots[c.index()]
    }

    /// The breaker settings in use.
    pub fn config(&self) -> BreakerConfig {
        self.cfg.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Change the breaker settings (tests use short waits).
    pub fn set_config(&self, cfg: BreakerConfig) {
        *self.cfg.write().unwrap_or_else(|p| p.into_inner()) = cfg;
    }

    /// Set the job workers the job shares are sized from.
    pub fn set_workers(&self, n: usize) {
        self.workers.store(n.max(1), Ordering::Relaxed);
    }

    /// The database connections `c` may hold at once.
    pub fn pool_share(&self, c: Compartment) -> u32 {
        c.pool_share(self.pool)
    }

    /// The requests (or, for job compartments, jobs) `c` may run at once.
    pub fn work_share(&self, c: Compartment) -> usize {
        if c.priority() == Priority::Background {
            c.work_share(self.workers.load(Ordering::Relaxed))
        } else {
            c.work_share(self.requests)
        }
    }

    /// `c`'s deadline for one request.
    pub fn deadline(&self, c: Compartment) -> Duration {
        Duration::from_millis(self.slot(c).deadline_ms.load(Ordering::Relaxed))
    }

    /// Change `c`'s deadline.
    pub fn set_deadline(&self, c: Compartment, d: Duration) {
        self.slot(c)
            .deadline_ms
            .store(d.as_millis().max(1) as u64, Ordering::Relaxed);
    }

    /// How long work in `c` waits for its pool share.
    pub fn share_wait(&self, _c: Compartment) -> Duration {
        self.cfg
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .share_wait
    }

    /// Call `f` on every state change (after it is made, outside any lock).
    pub fn on_change(&self, f: impl Fn(&Change) + Send + Sync + 'static) {
        self.listeners
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .push(Arc::new(f));
    }

    fn notify(&self, ch: Change) {
        eprintln!(
            "compartment {}: {} -> {}: {}",
            ch.compartment,
            ch.from.name(),
            ch.to.name(),
            ch.reason
        );
        let ls: Vec<Listener> = self
            .listeners
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        for l in ls {
            l(&ch);
        }
    }

    /// `c` is compiled in and wired: it starts up.
    pub fn enable(&self, c: Compartment) {
        let s = self.slot(c);
        if s.state
            .compare_exchange(ABSENT, UP, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            s.lock().since = SystemTime::now();
        }
    }

    /// Whether `c` is compiled in and wired (in any state).
    pub fn present(&self, c: Compartment) -> bool {
        self.slot(c).state.load(Ordering::Acquire) != ABSENT
    }

    /// `c`'s state now (`None`: not in this server).
    pub fn state(&self, c: Compartment) -> Option<State> {
        match self.slot(c).state.load(Ordering::Acquire) {
            ABSENT => None,
            raw => Some(public_state(raw)),
        }
    }

    /// `c` could not start: it is off with `reason`. With a [`Starter`]
    /// ([`Registry::set_starter`]) it is tried again by the supervisor.
    pub fn start_failed(&self, c: Compartment, reason: impl Into<String>) {
        let reason = reason.into();
        let s = self.slot(c);
        let from = {
            let mut i = s.lock();
            let from = s.state.swap(OFF, Ordering::AcqRel);
            let retry = self.config().start_retry;
            i.reason = Some(reason.clone());
            i.since = SystemTime::now();
            i.start_tries = 0;
            i.next_start = Instant::now() + retry;
            from
        };
        if from != OFF {
            self.notify(Change {
                compartment: c,
                from: if from == ABSENT {
                    State::Up
                } else {
                    public_state(from)
                },
                to: State::Off,
                reason,
                manual: false,
            });
        }
    }

    /// What tries `c` again while it is off because it could not start.
    pub fn set_starter(&self, c: Compartment, starter: Starter) {
        self.slot(c).lock().starter = Some(starter);
    }

    /// An operator switches `c` off: its routes answer "temporarily
    /// unavailable" and its jobs wait until it is switched on.
    pub fn switch_off(&self, c: Compartment, reason: impl Into<String>) {
        let reason = reason.into();
        let s = self.slot(c);
        let from = {
            let mut i = s.lock();
            i.manual = true;
            i.reason = Some(reason.clone());
            i.since = SystemTime::now();
            s.state.swap(OFF, Ordering::AcqRel)
        };
        if from != ABSENT && from != OFF {
            self.notify(Change {
                compartment: c,
                from: public_state(from),
                to: State::Off,
                reason,
                manual: true,
            });
        }
    }

    /// An operator switches `c` on again (a compartment that never
    /// started is tried at once).
    pub fn switch_on(&self, c: Compartment, reason: impl Into<String>) {
        let reason = reason.into();
        let s = self.slot(c);
        let changed = {
            let mut i = s.lock();
            if !i.manual {
                false
            } else {
                i.manual = false;
                i.since = SystemTime::now();
                if i.starter.is_some() && i.start_tries > 0 {
                    // It had not started: the supervisor tries now.
                    i.next_start = Instant::now();
                    false
                } else {
                    i.reason = None;
                    i.failures = 0;
                    i.prev_failures = 0;
                    s.state.store(UP, Ordering::Release);
                    true
                }
            }
        };
        if changed {
            self.notify(Change {
                compartment: c,
                from: State::Off,
                to: State::Up,
                reason,
                manual: true,
            });
        }
    }

    /// The shedding level now. Held back by the host, background jobs
    /// wait (level 1 at least).
    pub fn shed_level(&self) -> u8 {
        let host = u8::from(self.host.load(Ordering::Relaxed) > 0);
        self.shed
            .load(Ordering::Relaxed)
            .max(self.shed_floor.load(Ordering::Relaxed))
            .max(host)
    }

    /// The host supervisor's level for this site (0: its nominal share).
    /// Above 0, visitors' requests queue for fewer places
    /// ([`Registry::queue`]) and background jobs wait; sign-in, editing,
    /// health and the control room keep their shares.
    pub fn set_host_level(&self, level: u8) {
        let level = level.min(crate::supervisor::MAX_LEVEL);
        let before = self.host.swap(level, Ordering::Relaxed);
        if before != level {
            eprintln!("shedding: the host holds this site back at level {before} -> {level}");
            // Fewer places, or none: let the waiting look again.
            self.gate.freed.notify_waiters();
        }
    }

    /// The places for visitors' requests at host level `level` (> 0): the
    /// pages' share halved per level, never under [`HOST_MIN_PLACES`].
    pub fn host_places(&self, level: u8) -> usize {
        (self.work_share(Compartment::Pages) >> level).max(HOST_MIN_PLACES)
    }

    /// Wait for a place for work of `c` while the host holds this site
    /// back: visitors' work (priority [`Priority::Pages`]) queues for
    /// [`Registry::host_places`] places, at most [`HOST_QUEUE_WAIT`], and
    /// at most [`HOST_QUEUE_DEPTH`] times the places wait; past either it
    /// is refused as busy. Every other priority, and every request at
    /// level 0, passes at once without a place.
    pub async fn queue(&self, c: Compartment) -> Result<Option<Place<'_>>, Refused> {
        if self.host.load(Ordering::Relaxed) == 0 || c.priority() != Priority::Pages {
            return Ok(None);
        }
        let busy = Refused {
            compartment: c,
            why: Refusal::Busy,
            retry_after: HOST_QUEUE_WAIT,
        };
        let deadline = tokio::time::Instant::now() + HOST_QUEUE_WAIT;
        let mut waiting: Option<Waiting<'_>> = None;
        loop {
            let freed = self.gate.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            let level = self.host.load(Ordering::Relaxed);
            if level == 0 {
                return Ok(None);
            }
            let places = self.host_places(level);
            if self.gate.in_flight.fetch_add(1, Ordering::AcqRel) < places {
                return Ok(Some(Place(&self.gate)));
            }
            self.gate.in_flight.fetch_sub(1, Ordering::AcqRel);
            if waiting.is_none() {
                if self.gate.waiting.fetch_add(1, Ordering::AcqRel) >= places * HOST_QUEUE_DEPTH {
                    self.gate.waiting.fetch_sub(1, Ordering::AcqRel);
                    return Err(busy);
                }
                waiting = Some(Waiting(&self.gate));
            }
            if tokio::time::timeout_at(deadline, freed).await.is_err() {
                return Err(busy);
            }
        }
    }

    /// Set a shedding level by hand (0 lets the monitor decide alone).
    pub fn set_shed_floor(&self, level: u8) {
        self.shed_floor
            .store(level.min(MAX_SHED), Ordering::Relaxed);
    }

    /// The shedding readings.
    pub fn pressure(&self) -> Pressure {
        Pressure {
            level: self.shed_level(),
            floor: self.shed_floor.load(Ordering::Relaxed),
            queue_ms: f64::from_bits(self.queue_ms.load(Ordering::Relaxed)),
            lag_ms: f64::from_bits(self.lag_ms.load(Ordering::Relaxed)),
            host: self.host.load(Ordering::Relaxed),
            waiting: self.gate.waiting.load(Ordering::Relaxed),
        }
    }

    /// Record how long work waited for a database connection or a render
    /// slot (zero when it did not wait).
    pub fn note_wait(&self, waited: Duration) {
        let us = waited.as_micros().min(u64::MAX as u128) as u64;
        self.queue.min_us.fetch_min(us, Ordering::Relaxed);
        self.queue.samples.fetch_add(1, Ordering::Relaxed);
    }

    /// Whether work of `c` would be admitted now (no change made).
    pub fn would_admit(&self, c: Compartment) -> bool {
        let s = self.slot(c);
        match s.state.load(Ordering::Acquire) {
            ABSENT => true,
            UP => {
                self.shed_level() < c.priority().shed_at()
                    && s.in_flight.load(Ordering::Relaxed) < self.work_share(c)
            }
            OPEN => !self.held() && Instant::now() >= s.lock().open_until,
            _ => false,
        }
    }

    /// Admit one request or job of `c`, or say why not. The ticket records
    /// how it ended ([`Ticket::finish`]).
    pub fn admit(self: &Arc<Self>, c: Compartment) -> Result<Ticket, Refused> {
        let s = self.slot(c);
        let refused = |why, retry_after| {
            Err(Refused {
                compartment: c,
                why,
                retry_after,
            })
        };
        let mut trial = false;
        let mut noted = 0;
        match s.state.load(Ordering::Acquire) {
            ABSENT => return Ok(Ticket::untracked(self.clone(), c)),
            UP => {
                if self.shed_level() >= c.priority().shed_at() {
                    return refused(Refusal::Shed, Duration::from_secs(5));
                }
            }
            OPEN => {
                let now = Instant::now();
                let i = s.lock();
                if now < i.open_until {
                    return refused(Refusal::Degraded, i.open_until - now);
                }
                // Held by the operators: no trial until they bring it back.
                if self.held() {
                    return refused(Refusal::Degraded, Duration::from_secs(5));
                }
                // The wait is over: this one is the trial.
                if s.state
                    .compare_exchange(OPEN, TRIAL, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return refused(Refusal::Degraded, Duration::from_secs(1));
                }
                trial = true;
                noted = i.failures_total;
            }
            TRIAL => return refused(Refusal::Degraded, Duration::from_secs(1)),
            _ => {
                let i = s.lock();
                let wait = if i.manual {
                    Duration::from_secs(60)
                } else {
                    i.next_start
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_secs(1))
                };
                return refused(Refusal::Off, wait);
            }
        }
        let n = s.in_flight.fetch_add(1, Ordering::AcqRel);
        if !trial && n >= self.work_share(c) {
            s.in_flight.fetch_sub(1, Ordering::AcqRel);
            return refused(Refusal::Busy, Duration::from_secs(1));
        }
        Ok(Ticket {
            reg: self.clone(),
            c,
            trial,
            noted,
            tracked: true,
            done: false,
        })
    }

    fn record(&self, c: Compartment, trial: bool, noted: u64, outcome: Outcome) {
        let s = self.slot(c);
        // A trial that answered neither way but hit a failure counted on
        // its own (a share that ran out) failed.
        let hit = trial && outcome == Outcome::Neutral && s.lock().failures_total > noted;
        let outcome = if hit {
            Outcome::Failure("its share of the database pool was used up".into())
        } else {
            outcome
        };
        match outcome {
            Outcome::Success => {
                if trial {
                    self.close(c, &[TRIAL], "recovered: a trial request succeeded", false);
                } else {
                    s.calls.fetch_add(1, Ordering::Relaxed);
                }
            }
            Outcome::Neutral => {
                if trial {
                    // Not a verdict: the next request is the trial.
                    let mut i = s.lock();
                    i.open_until = Instant::now();
                    let _ =
                        s.state
                            .compare_exchange(TRIAL, OPEN, Ordering::AcqRel, Ordering::Acquire);
                }
            }
            Outcome::Failure(msg) => self.failed(c, trial, msg),
        }
    }

    /// One failure of `c` outside a request (a template the publisher
    /// could not render, a start check, a share that ran out).
    pub fn note_failure(&self, c: Compartment, msg: impl Into<String>) {
        if self.present(c) {
            self.failed(c, false, msg.into());
        }
    }

    /// Record `msg` as `c`'s latest problem without counting it towards its
    /// breaker (a page the publisher could not render: that page keeps its
    /// copy, the others are fine).
    pub fn report(&self, c: Compartment, msg: impl Into<String>) {
        if self.present(c) {
            let s = self.slot(c);
            let mut i = s.lock();
            i.failures_total += 1;
            if s.state.load(Ordering::Acquire) == UP {
                i.reason = Some(format!("last failure: {}", msg.into()));
            }
        }
    }

    fn failed(&self, c: Compartment, trial: bool, msg: String) {
        let cfg = self.config();
        let s = self.slot(c);
        let now = Instant::now();
        let change = {
            let mut i = s.lock();
            i.failures_total += 1;
            if trial {
                i.open_for = (i.open_for * 2).clamp(cfg.open_for, cfg.max_open_for);
                i.open_until = now + i.open_for;
                i.reason = Some(format!("a trial failed: {msg}"));
                let _ = s
                    .state
                    .compare_exchange(TRIAL, OPEN, Ordering::AcqRel, Ordering::Acquire);
                return;
            }
            // Two windows: this one and the last.
            let age = now.duration_since(i.window_start);
            if age >= cfg.window {
                let calls = s.calls.swap(0, Ordering::Relaxed);
                if age < cfg.window * 2 {
                    i.prev_calls = calls;
                    i.prev_failures = i.failures;
                } else {
                    i.prev_calls = 0;
                    i.prev_failures = 0;
                }
                i.failures = 0;
                i.window_start = now;
            }
            i.failures += 1;
            s.calls.fetch_add(1, Ordering::Relaxed);
            let failures = i.failures + i.prev_failures;
            let calls = s.calls.load(Ordering::Relaxed) + i.prev_calls;
            let trip = s.state.load(Ordering::Acquire) == UP
                && failures >= cfg.min_failures
                && f64::from(failures) >= cfg.failure_ratio * calls as f64;
            if trip {
                i.trips += 1;
                i.open_for = cfg.open_for;
                i.open_until = now + cfg.open_for;
                let reason = format!(
                    "{failures} failures in {} s; the last: {msg}",
                    (cfg.window * 2).as_secs()
                );
                i.reason = Some(reason.clone());
                i.since = SystemTime::now();
                i.failures = 0;
                i.prev_failures = 0;
                s.calls.store(0, Ordering::Relaxed);
                i.prev_calls = 0;
                s.state.store(OPEN, Ordering::Release);
                Some(reason)
            } else {
                if i.reason.is_none() || s.state.load(Ordering::Acquire) == UP {
                    i.reason = Some(format!("last failure: {msg}"));
                }
                None
            }
        };
        if let Some(reason) = change {
            self.notify(Change {
                compartment: c,
                from: State::Up,
                to: State::Degraded,
                reason,
                manual: false,
            });
        }
    }

    /// Close `c`'s breaker if it is in one of `from` (a compare-and-swap:
    /// an operator's switch-off made meanwhile is never undone by a trial
    /// that ends after it). `false` if it was not.
    fn close(&self, c: Compartment, from: &[u8], why: &str, manual: bool) -> bool {
        let s = self.slot(c);
        let was = {
            let mut i = s.lock();
            let Some(was) = from.iter().copied().find(|f| {
                s.state
                    .compare_exchange(*f, UP, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            }) else {
                return false;
            };
            i.failures = 0;
            i.prev_failures = 0;
            i.prev_calls = 0;
            i.window_start = Instant::now();
            i.open_for = Duration::ZERO;
            i.reason = None;
            i.since = SystemTime::now();
            s.calls.store(0, Ordering::Relaxed);
            was
        };
        self.notify(Change {
            compartment: c,
            from: public_state(was),
            to: State::Up,
            reason: why.to_string(),
            manual,
        });
        true
    }

    /// The operators' hold: while it is on, nothing comes back on its own
    /// (no trial of a degraded compartment, no new start of one that could
    /// not start); only an operator brings one back
    /// ([`Registry::bring_back`], [`Registry::switch_on`]). A switch-off
    /// is never undone automatically, hold or not.
    pub fn set_hold(&self, on: bool) {
        self.hold.store(on, Ordering::Relaxed);
    }

    /// Whether the operators' hold is on.
    pub fn held(&self) -> bool {
        self.hold.load(Ordering::Relaxed)
    }

    /// An operator brings `c` back now: switched on if they had switched it
    /// off, its breaker closed if it is degraded, tried at once if it could
    /// not start (even under the hold). `false` when it was up already.
    pub fn bring_back(&self, c: Compartment, reason: impl Into<String>) -> bool {
        let reason = reason.into();
        let s = self.slot(c);
        match s.state.load(Ordering::Acquire) {
            OPEN | TRIAL => self.close(c, &[OPEN, TRIAL], &reason, true),
            OFF => {
                let manual = s.lock().manual;
                if manual {
                    self.switch_on(c, reason);
                } else {
                    let mut i = s.lock();
                    i.forced = true;
                    i.next_start = Instant::now();
                }
                true
            }
            _ => false,
        }
    }

    /// Every compartment in this server, with its state and reason.
    pub fn snapshot(&self) -> Vec<Status> {
        let now = Instant::now();
        Compartment::ALL
            .into_iter()
            .filter_map(|c| {
                let s = self.slot(c);
                let raw = s.state.load(Ordering::Acquire);
                if raw == ABSENT {
                    return None;
                }
                let i = s.lock();
                let retry_in = match raw {
                    OPEN => Some(i.open_until.saturating_duration_since(now)),
                    OFF if !i.manual && i.starter.is_some() => {
                        Some(i.next_start.saturating_duration_since(now))
                    }
                    _ => None,
                };
                Some(Status {
                    compartment: c,
                    name: c.name(),
                    priority: c.priority().name(),
                    state: public_state(raw),
                    reason: i.reason.clone(),
                    since_unix: i
                        .since
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0),
                    retry_in_s: retry_in.map(|d| d.as_secs_f64()),
                    manual: i.manual,
                    in_flight: s.in_flight.load(Ordering::Relaxed),
                    work_share: self.work_share(c),
                    pool_share: self.pool_share(c),
                    deadline_s: self.deadline(c).as_secs_f64(),
                    trips: i.trips,
                    failures: i.failures_total,
                })
            })
            .collect()
    }

    /// Run the shedding monitor (on the current Tokio runtime) until the
    /// registry is dropped everywhere else.
    pub fn spawn_monitor(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            let mut last = Instant::now();
            let (mut ticks, mut lag_high, mut level) = (0u32, 0u32, 0u8);
            let mut calm_since = Instant::now();
            loop {
                tick.tick().await;
                let Some(reg) = weak.upgrade() else { return };
                let now = Instant::now();
                let lag = now.duration_since(last).saturating_sub(TICK);
                last = now;
                lag_high = if lag >= LAG_TARGET { lag_high + 1 } else { 0 };
                reg.lag_ms
                    .store((lag.as_secs_f64() * 1e3).to_bits(), Ordering::Relaxed);
                ticks += 1;
                if ticks < INTERVAL_TICKS && lag_high < 3 {
                    continue;
                }
                ticks = 0;
                let samples = reg.queue.samples.swap(0, Ordering::Relaxed);
                let min_us = reg.queue.min_us.swap(u64::MAX, Ordering::Relaxed);
                let queue = if samples == 0 {
                    Duration::ZERO
                } else {
                    Duration::from_micros(min_us)
                };
                reg.queue_ms
                    .store((queue.as_secs_f64() * 1e3).to_bits(), Ordering::Relaxed);
                // Requests waiting is overload of the engine: shed one
                // priority more each interval it lasts. A starved runtime
                // alone (a busy machine) sheds background jobs only.
                let queued = queue >= QUEUE_TARGET;
                let starved = lag_high >= 3;
                let cap = if queued {
                    MAX_SHED
                } else if starved {
                    1
                } else {
                    0
                };
                let before = level;
                if queued || starved {
                    if level < cap {
                        level += 1;
                    }
                    calm_since = now;
                } else if level > 0 && now.duration_since(calm_since) >= CALM_FOR {
                    level -= 1;
                    calm_since = now;
                }
                if level != before {
                    eprintln!(
                        "shedding: level {before} -> {level} (shortest wait {:.0} ms, lag {:.0} \
                         ms)",
                        queue.as_secs_f64() * 1e3,
                        lag.as_secs_f64() * 1e3
                    );
                    reg.shed.store(level, Ordering::Relaxed);
                }
            }
        })
    }

    /// Follow the host supervisor's share for this site
    /// ([`crate::supervisor::SiteShare`], published at `path`): its level
    /// every [`HOST_LOOK`]. No file, or a stale one, is the nominal share.
    pub fn spawn_host_watch(
        self: &Arc<Self>,
        path: std::path::PathBuf,
    ) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(HOST_LOOK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(reg) = weak.upgrade() else { return };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                let level =
                    crate::supervisor::read_site_share(&path).map_or(0, |s| s.level_at(now));
                reg.set_host_level(level);
            }
        })
    }

    /// Run the supervisor (on the current Tokio runtime): it tries the
    /// compartments that could not start again, with a growing wait.
    pub fn spawn_supervisor(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(reg) = weak.upgrade() else { return };
                for c in Compartment::ALL {
                    reg.try_start(c).await;
                }
            }
        })
    }

    async fn try_start(&self, c: Compartment) {
        let s = self.slot(c);
        let starter = {
            let i = s.lock();
            if s.state.load(Ordering::Acquire) != OFF
                || i.manual
                || Instant::now() < i.next_start
                || (self.held() && !i.forced)
            {
                return;
            }
            match &i.starter {
                Some(st) => Some(st.clone()),
                // Off without a starter: only an injected misconfiguration
                // comes back on its own.
                None if injected_misconfig(&i) => None,
                None => return,
            }
        };
        let r = if self.fault(c) == Some(Fault::Misconfig) {
            Err("misconfigured (an injected fault)".to_string())
        } else {
            match starter {
                Some(st) => st().await,
                None => Ok(()),
            }
        };
        let cfg = self.config();
        let changed = {
            let mut i = s.lock();
            if s.state.load(Ordering::Acquire) != OFF || i.manual {
                return;
            }
            i.forced = false;
            match r {
                Ok(()) => {
                    i.reason = None;
                    i.start_tries = 0;
                    i.failures = 0;
                    i.prev_failures = 0;
                    i.since = SystemTime::now();
                    s.state.store(UP, Ordering::Release);
                    Some("started".to_string())
                }
                Err(e) => {
                    i.start_tries = i.start_tries.saturating_add(1);
                    let wait = cfg
                        .start_retry
                        .saturating_mul(1 << i.start_tries.min(6))
                        .min(cfg.max_open_for);
                    i.next_start = Instant::now() + wait;
                    i.reason = Some(e);
                    None
                }
            }
        };
        if let Some(reason) = changed {
            self.notify(Change {
                compartment: c,
                from: State::Off,
                to: State::Up,
                reason,
                manual: false,
            });
        }
    }

    // ----- fault injection (tests) -----------------------------------------

    /// The fault injected into `c`, if any (always `None` without the
    /// `fault-injection` feature, and in release builds).
    #[inline]
    pub fn fault(&self, c: Compartment) -> Option<Fault> {
        #[cfg(all(feature = "fault-injection", debug_assertions))]
        {
            Fault::from_u8(self.slot(c).fault.load(Ordering::Relaxed))
        }
        #[cfg(not(all(feature = "fault-injection", debug_assertions)))]
        {
            let _ = c;
            None
        }
    }

    /// Put `fault` into `c` (the fault-injection suite). A
    /// misconfiguration switches it off at once, as a start check would.
    #[cfg(all(feature = "fault-injection", debug_assertions))]
    pub fn inject(&self, c: Compartment, fault: Fault) {
        self.slot(c).fault.store(fault as u8, Ordering::Relaxed);
        if fault == Fault::Misconfig {
            self.start_failed(c, MISCONFIG_REASON);
        }
    }

    /// Remove the fault from `c`: it recovers on its own.
    #[cfg(all(feature = "fault-injection", debug_assertions))]
    pub fn clear(&self, c: Compartment) {
        self.slot(c).fault.store(0, Ordering::Relaxed);
    }
}

#[cfg(all(feature = "fault-injection", debug_assertions))]
const MISCONFIG_REASON: &str = "misconfigured (an injected fault)";

/// Whether a compartment is off for an injected misconfiguration (under
/// its slot's lock).
fn injected_misconfig(i: &SlotInner) -> bool {
    #[cfg(all(feature = "fault-injection", debug_assertions))]
    {
        i.reason.as_deref() == Some(MISCONFIG_REASON)
    }
    #[cfg(not(all(feature = "fault-injection", debug_assertions)))]
    {
        let _ = i;
        false
    }
}

/// One compartment's state, as reported.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    #[serde(skip)]
    pub compartment: Compartment,
    pub name: &'static str,
    pub priority: &'static str,
    pub state: State,
    pub reason: Option<String>,
    pub since_unix: u64,
    /// When it is tried again (degraded, or off after a failed start).
    pub retry_in_s: Option<f64>,
    /// Switched off by an operator.
    pub manual: bool,
    pub in_flight: usize,
    pub work_share: usize,
    pub pool_share: u32,
    pub deadline_s: f64,
    /// Times its breaker opened, and its failures, since the start.
    pub trips: u64,
    pub failures: u64,
}

/// Admission to a compartment: decrements its work in flight when dropped
/// (a request whose client went away counts as neither success nor
/// failure).
#[must_use]
pub struct Ticket {
    reg: Arc<Registry>,
    c: Compartment,
    trial: bool,
    /// Failures counted for `c` when this trial was admitted.
    noted: u64,
    tracked: bool,
    done: bool,
}

impl Ticket {
    fn untracked(reg: Arc<Registry>, c: Compartment) -> Ticket {
        Ticket {
            reg,
            c,
            trial: false,
            noted: 0,
            tracked: false,
            done: false,
        }
    }

    pub fn compartment(&self) -> Compartment {
        self.c
    }

    /// Whether this is the trial of a degraded compartment.
    pub fn is_trial(&self) -> bool {
        self.trial
    }

    /// Record how the work ended.
    pub fn finish(mut self, outcome: Outcome) {
        self.done = true;
        if self.tracked {
            self.reg.record(self.c, self.trial, self.noted, outcome);
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if !self.tracked {
            return;
        }
        if !self.done {
            self.reg
                .record(self.c, self.trial, self.noted, Outcome::Neutral);
        }
        self.reg
            .slot(self.c)
            .in_flight
            .fetch_sub(1, Ordering::AcqRel);
    }
}

// ----- the compartment work runs in ------------------------------------------

/// The compartment some work runs in, and its server's registry.
#[derive(Clone)]
pub struct Scope {
    pub compartment: Compartment,
    pub registry: Arc<Registry>,
    /// Pool share permits this piece of work (one request, one job) holds
    /// now: its second connection at once takes none, so work that needs
    /// two connections can never wait for itself (engine-db).
    pub held: Arc<AtomicUsize>,
}

impl Scope {
    pub fn new(compartment: Compartment, registry: Arc<Registry>) -> Scope {
        Scope {
            compartment,
            registry,
            held: Arc::default(),
        }
    }
}

tokio::task_local! {
    static TASK: Scope;
}

thread_local! {
    static THREAD: std::cell::RefCell<Option<Scope>> = const { std::cell::RefCell::new(None) };
}

/// The compartment the current work runs in (the task's, or for blocking
/// work, the thread's: [`carry`]).
#[inline]
pub fn current() -> Option<Scope> {
    TASK.try_with(Clone::clone)
        .ok()
        .or_else(|| THREAD.with(|t| t.borrow().clone()))
}

/// Run `fut` in compartment `c` of `registry`.
pub async fn within<F: Future>(c: Compartment, registry: Arc<Registry>, fut: F) -> F::Output {
    TASK.scope(Scope::new(c, registry), fut).await
}

/// Run `f` with `scope` as this thread's compartment (`None`: as it is).
pub fn on_thread<R>(scope: Option<Scope>, f: impl FnOnce() -> R) -> R {
    let Some(scope) = scope else { return f() };
    let prev = THREAD.with(|t| t.replace(Some(scope)));
    struct Restore(Option<Scope>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            THREAD.with(|t| *t.borrow_mut() = prev);
        }
    }
    let _r = Restore(prev);
    f()
}

/// `f` with the current compartment carried along, for work that runs on
/// another thread (`spawn_blocking`). [`crate::dev::carry`] calls it.
pub fn carry<R>(f: impl FnOnce() -> R) -> impl FnOnce() -> R {
    let scope = current();
    move || on_thread(scope, f)
}

/// A compartment that refused work, as an error: in a template function's
/// error chain, the page answers "temporarily unavailable" for that
/// compartment ([`unavailable_in`]).
#[derive(Debug, Clone, Copy)]
pub struct Unavailable {
    pub compartment: Compartment,
    pub retry_after: Duration,
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is temporarily unavailable", self.compartment)
    }
}

impl std::error::Error for Unavailable {}

/// The compartment that refused, anywhere in `e`'s chain (through template
/// errors too).
pub fn unavailable_in(e: &(dyn std::error::Error + 'static)) -> Option<Unavailable> {
    let mut found = None;
    crate::templates::any_cause(e, &mut |link| {
        if let Some(u) = link.downcast_ref::<Unavailable>() {
            found = Some(*u);
            true
        } else {
            false
        }
    });
    found
}

/// Run `f`, synchronous work of compartment `c` inside other work (search
/// inside a page): admitted by `c`'s breaker, its queries on `c`'s share,
/// its outcome counted for `c`. Refused, it fails with [`Unavailable`].
/// Outside any compartment (a build), `f` runs as it is.
pub fn nested<T>(c: Compartment, f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let Some(outer) = current() else { return f() };
    let reg = outer.registry;
    if !reg.present(c) {
        return f();
    }
    let ticket = match reg.admit(c) {
        Ok(t) => t,
        Err(r) => {
            return Err(anyhow::Error::new(Unavailable {
                compartment: c,
                retry_after: r.retry_after,
            }));
        }
    };
    let scope = Scope::new(c, reg.clone());
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        on_thread(Some(scope), || -> anyhow::Result<T> {
            #[cfg(all(feature = "fault-injection", debug_assertions))]
            match reg.fault(c) {
                Some(Fault::Panic) => panic!("injected panic in {c}"),
                Some(Fault::DbError) | Some(Fault::ExhaustPool) => {
                    anyhow::bail!("injected database error in {c}")
                }
                Some(Fault::Timeout) => {
                    std::thread::sleep(reg.deadline(c));
                    anyhow::bail!("{c} timed out (an injected fault)")
                }
                _ => {}
            }
            f()
        })
    }));
    let failure = match ran {
        Ok(Ok(v)) => {
            ticket.finish(Outcome::Success);
            return Ok(v);
        }
        Ok(Err(e)) if unavailable_in(e.as_ref()).is_some() => {
            ticket.finish(Outcome::Neutral);
            return Err(e);
        }
        // A database that is down is the database's, not this
        // compartment's: the page handles it as before.
        Ok(Err(e)) if is_unavailable_db(&e) => {
            ticket.finish(Outcome::Neutral);
            return Err(e);
        }
        Ok(Err(e)) => format!("{e:#}"),
        Err(p) => format!("panicked: {}", panic_message(&*p)),
    };
    // The page around it answers "temporarily unavailable" for `c`, and
    // only `c` counts the failure.
    eprintln!("{c}: {failure}");
    ticket.finish(Outcome::Failure(failure));
    Err(anyhow::Error::new(Unavailable {
        compartment: c,
        retry_after: Duration::from_secs(5),
    }))
}

/// Run `f`, background work of compartment `c` that is not a request or a
/// job (the feeds, sitemap and social cards a publish writes beside its
/// pages): admitted by `c`'s breaker when `reg` is given (a running
/// server), its outcome counted for `c`, a panic caught and turned into
/// its error. Without a registry (`engine build`, a command) `f` runs as
/// it is, its panic caught all the same. Refused, it fails with
/// [`Unavailable`] without running: the caller keeps what it had.
pub fn isolated<T>(
    reg: Option<&Arc<Registry>>,
    c: Compartment,
    f: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let Some(reg) = reg.filter(|r| r.present(c)) else {
        return match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(r) => r,
            Err(p) => Err(anyhow::anyhow!("{c} panicked: {}", panic_message(&*p))),
        };
    };
    let ticket = match reg.admit(c) {
        Ok(t) => t,
        Err(r) => {
            return Err(anyhow::Error::new(Unavailable {
                compartment: c,
                retry_after: r.retry_after,
            }));
        }
    };
    let scope = Scope::new(c, reg.clone());
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        on_thread(Some(scope), || -> anyhow::Result<T> {
            #[cfg(all(feature = "fault-injection", debug_assertions))]
            match reg.fault(c) {
                Some(Fault::Panic) => panic!("injected panic in {c}"),
                Some(Fault::DbError) | Some(Fault::ExhaustPool) => {
                    anyhow::bail!("injected database error in {c}")
                }
                Some(Fault::Timeout) => anyhow::bail!("{c} timed out (an injected fault)"),
                _ => {}
            }
            f()
        })
    }));
    match ran {
        Ok(Ok(v)) => {
            ticket.finish(Outcome::Success);
            Ok(v)
        }
        Ok(Err(e)) if is_unavailable_db(&e) => {
            ticket.finish(Outcome::Neutral);
            Err(e)
        }
        Ok(Err(e)) => {
            ticket.finish(Outcome::Failure(format!("{e:#}")));
            Err(e)
        }
        Err(p) => {
            let msg = format!("{c} panicked: {}", panic_message(&*p));
            ticket.finish(Outcome::Failure(msg.clone()));
            Err(anyhow::anyhow!(msg))
        }
    }
}

/// Whether `e` says the database is unreachable (sqlx's pool timing out
/// or closed, connection errors): engine-db's outage handling answers
/// those, not a compartment's breaker. A string test, as core does not
/// know sqlx.
fn is_unavailable_db(e: &anyhow::Error) -> bool {
    let text = format!("{e:#}");
    text.contains("database is unavailable")
        || text.contains("pool timed out")
        || text.contains("attempted to acquire a connection on a closed pool")
}

// ----- routes ----------------------------------------------------------------

#[derive(Clone)]
struct Guard {
    reg: Arc<Registry>,
    c: Compartment,
    /// Path prefixes that pass through untouched (static assets a router
    /// also serves).
    skip: &'static [&'static str],
}

/// The routes of a compartment that may start later
/// ([`Registry::set_starter`]): mounted under fixed path prefixes at once,
/// answering "temporarily unavailable" until [`Late::set`] gives them their
/// router.
#[derive(Clone, Default)]
pub struct Late(Arc<std::sync::OnceLock<Router>>);

impl Late {
    /// Give the routes their router (once); `false` if they had one.
    pub fn set(&self, r: Router) -> bool {
        self.0.set(r).is_ok()
    }

    pub fn is_set(&self) -> bool {
        self.0.get().is_some()
    }

    /// A router for every path under `prefixes` (`/_engine/shop/`), in
    /// compartment `c`.
    pub fn router(&self, c: Compartment, prefixes: &[&str]) -> Router {
        let mut r = Router::new();
        for p in prefixes {
            let me = self.clone();
            let handler = axum::routing::any(move |req: Request| {
                let me = me.clone();
                async move {
                    use tower::ServiceExt as _;
                    match me.0.get() {
                        Some(r) => match r.clone().oneshot(fresh(req)).await {
                            Ok(resp) => resp,
                            Err(never) => match never {},
                        },
                        None => unavailable_response(c, Duration::from_secs(5), false),
                    }
                }
            });
            // The prefix itself (a page such as `/account/payments/`) and
            // everything under it (a catch-all never matches the empty rest).
            r = r
                .route(p, handler.clone())
                .route(&format!("{p}{{*rest}}"), handler);
        }
        r
    }
}

/// `req` without what the outer route matched (its path parameters), so
/// the late router matches it afresh; the peer address is kept.
fn fresh(req: Request) -> Request {
    let (parts, body) = req.into_parts();
    let mut out = Request::new(body);
    *out.method_mut() = parts.method;
    *out.uri_mut() = parts.uri;
    *out.version_mut() = parts.version;
    *out.headers_mut() = parts.headers;
    if let Some(peer) = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    {
        out.extensions_mut().insert(*peer);
    }
    out
}

/// `router`'s routes in compartment `c`: refused at once while `c` is
/// degraded, off or shed; each request in `c`'s scope (its pool share),
/// ended at `c`'s deadline, a panic caught; how it ended counted for `c`'s
/// breaker. Published files never pass through here.
pub fn guard(router: Router, reg: &Arc<Registry>, c: Compartment) -> Router {
    guard_except(router, reg, c, &[])
}

/// [`guard`], with requests under `skip` (static assets the router also
/// serves, like `/_engine/ui/`) passed through untouched.
pub fn guard_except(
    router: Router,
    reg: &Arc<Registry>,
    c: Compartment,
    skip: &'static [&'static str],
) -> Router {
    reg.enable(c);
    router.layer(axum::middleware::from_fn_with_state(
        Guard {
            reg: reg.clone(),
            c,
            skip,
        },
        guarded,
    ))
}

fn wants_json(c: Compartment, req: &Request) -> bool {
    if c.answers_json() || req.uri().path().starts_with("/api/") {
        return true;
    }
    let accept = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    accept.contains("application/json") && !accept.contains("text/html")
}

async fn guarded(AxState(g): AxState<Guard>, req: Request, next: Next) -> Response {
    if g.skip.iter().any(|p| req.uri().path().starts_with(p)) {
        return next.run(req).await;
    }
    let json = wants_json(g.c, &req);
    // Held back by the host: visitors wait their turn first (not counted
    // as the engine's own queue, so sign-in and editing are not shed).
    let _place = match g.reg.queue(g.c).await {
        Ok(p) => p,
        Err(r) => return refused_response(&r, json),
    };
    let ticket = match g.reg.admit(g.c) {
        Ok(t) => t,
        Err(r) => return refused_response(&r, json),
    };
    let deadline = g.reg.deadline(g.c);
    #[cfg(all(feature = "fault-injection", debug_assertions))]
    let fault = g.reg.fault(g.c);
    let reg = g.reg.clone();
    let c = g.c;
    let inner = within(c, reg, async move {
        #[cfg(all(feature = "fault-injection", debug_assertions))]
        match fault {
            Some(Fault::Panic) => panic!("injected panic in {c}"),
            Some(Fault::Timeout) => tokio::time::sleep(deadline * 2).await,
            _ => {}
        }
        next.run(req).await
    });
    let ran = tokio::time::timeout(deadline, CatchUnwind(Box::pin(inner))).await;
    let retry = Refused {
        compartment: g.c,
        why: Refusal::Degraded,
        retry_after: Duration::from_secs(5),
    };
    match ran {
        Err(_) => {
            ticket.finish(Outcome::Failure(format!(
                "timed out after {:.1} s",
                deadline.as_secs_f64()
            )));
            refused_response(&retry, json)
        }
        Ok(Err(panic)) => {
            ticket.finish(Outcome::Failure(format!(
                "panicked: {}",
                panic_message(&*panic)
            )));
            refused_response(&retry, json)
        }
        #[allow(unused_mut)]
        Ok(Ok(mut resp)) => {
            #[cfg(all(feature = "fault-injection", debug_assertions))]
            if matches!(fault, Some(Fault::DbError) | Some(Fault::ExhaustPool))
                && !resp.status().is_server_error()
            {
                // Work that made no query: the fault reaches it at its
                // boundary, as the error it would have hit.
                resp = (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("{} (an injected fault)\n", fault.map_or("", |f| f.name())),
                )
                    .into_response();
            }
            // A `4xx` is the feature working (the request was wrong); a
            // `503` is someone else's refusal (the database's outage
            // handling), and so is a `507` (the storage floor): neither. A
            // full disk must not switch a feature off for its readers.
            let status = resp.status();
            let outcome = if matches!(
                status,
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::INSUFFICIENT_STORAGE
            ) {
                Outcome::Neutral
            } else if status.is_server_error() {
                Outcome::Failure(format!("answered {}", status.as_u16()))
            } else {
                Outcome::Success
            };
            ticket.finish(outcome);
            resp
        }
    }
}

/// A panic's message.
pub fn panic_message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic".to_string())
}

/// A future whose panic is caught (the request or job ends; the process
/// goes on).
pub struct CatchUnwind<F>(pub Pin<Box<F>>);

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Box<dyn std::any::Any + Send>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = self.0.as_mut();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(v)) => Poll::Ready(Ok(v)),
            Err(p) => Poll::Ready(Err(p)),
        }
    }
}

/// The answer to refused work: the "temporarily unavailable" page (or
/// JSON), `503`, `Retry-After`, never stored.
pub fn refused_response(r: &Refused, json: bool) -> Response {
    unavailable_response(r.compartment, r.retry_after, json)
}

/// `503 Service Unavailable` for `c`: a small styled, accessible page (or
/// a JSON error), `Retry-After` in whole seconds, never stored.
pub fn unavailable_response(c: Compartment, retry_after: Duration, json: bool) -> Response {
    let secs = retry_after.as_secs_f64().ceil().clamp(1.0, 3600.0) as u64;
    let (ctype, body) = if json {
        (
            "application/json",
            serde_json::json!({
                "error": "temporarily_unavailable",
                "compartment": c.name(),
                "message": format!("{} is temporarily unavailable. Please try again in a moment.", c.label()),
                "retry_after": secs,
            })
            .to_string(),
        )
    } else {
        ("text/html; charset=utf-8", unavailable_page(c, secs))
    };
    let mut resp = (StatusCode::SERVICE_UNAVAILABLE, body).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    h.insert(header::RETRY_AFTER, HeaderValue::from(secs));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(c.name()) {
        h.insert("x-hammerwright-compartment", v);
    }
    resp
}

/// The "temporarily unavailable" page: plain HTML and inline CSS (it
/// depends on no template, asset or feature), light and dark, readable at
/// a phone's width.
pub fn unavailable_page(c: Compartment, retry_secs: u64) -> String {
    // In the request's language (the engine's pages run in its scope;
    // anything else is English).
    use crate::i18n::fluent::Arg;
    let r = crate::i18n::current_or_builtin();
    let t = |id: &str, args: &[(&str, Arg)]| {
        let mut out = String::new();
        crate::templates::escape_html(&r.i18n.translate(&r.tag, id, args), &mut out)
            .expect("writing to a string");
        out
    };
    let (unit, n) = if retry_secs <= 1 {
        ("moment", 0)
    } else if retry_secs < 120 {
        ("seconds", retry_secs)
    } else {
        ("minutes", retry_secs.div_ceil(60))
    };
    let what = t(
        "unavailable-what",
        &[("compartment", Arg::Str(c.name().to_string()))],
    );
    let dir = if crate::i18n::data::is_rtl(&r.tag) {
        "rtl"
    } else {
        "ltr"
    };
    format!(
        "<!doctype html>\n<html lang=\"{lang}\" dir=\"{dir}\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta name=\"robots\" content=\"noindex\">\n<title>{title}</title>\n\
<style>{UNAVAILABLE_CSS}</style>\n</head>\n<body>\n<main>\n\
<h1>{title}</h1>\n\
<p>{text}</p>\n\
<p>{retry}</p>\n\
<p><a href=\"/\">{home}</a></p>\n</main>\n</body>\n</html>\n",
        lang = r.tag,
        title = t("unavailable-title", &[]),
        text = t("unavailable-text", &[("what", Arg::Str(what.clone()))]),
        retry = t(
            "unavailable-retry",
            &[("unit", Arg::Str(unit.into())), ("n", Arg::Num(n as f64)),]
        ),
        home = t("not-found-home", &[]),
    )
}

const UNAVAILABLE_CSS: &str = ":root{color-scheme:light dark;--bg:#f4f2ee;--fg:#1d1c1a;\
--muted:#4f4c46;--card:#fff;--line:#d6d1c7;--link:#8a4510}\
@media (prefers-color-scheme:dark){:root{--bg:#151412;--fg:#f3f0ea;--muted:#c9c3b8;\
--card:#1f1e1b;--line:#3b3934;--link:#f2aa63}}\
*{box-sizing:border-box}\
body{margin:0;padding:12vh 1rem 2rem;background:var(--bg);color:var(--fg);\
font:1.0625rem/1.6 system-ui,-apple-system,\"Segoe UI\",sans-serif}\
main{max-width:34rem;margin:0 auto;padding:1.75rem 1.5rem;background:var(--card);\
border:1px solid var(--line);border-radius:.5rem}\
h1{font-size:1.5rem;line-height:1.3;margin:0 0 .75rem}\
p{margin:.5rem 0;color:var(--muted)}\
a{color:var(--link);text-underline-offset:.15em}\
a:focus-visible{outline:3px solid var(--link);outline-offset:2px}";

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> Arc<Registry> {
        let r = Registry::new(8, 32, 4);
        r.set_config(BreakerConfig {
            window: Duration::from_secs(10),
            min_failures: 3,
            failure_ratio: 0.5,
            open_for: Duration::from_millis(30),
            max_open_for: Duration::from_millis(120),
            start_retry: Duration::from_millis(10),
            share_wait: Duration::from_millis(20),
        });
        r
    }

    #[test]
    fn names_round_trip_and_priorities_are_fixed() {
        for c in Compartment::ALL {
            assert_eq!(Compartment::from_name(c.name()), Some(c));
        }
        assert_eq!(Compartment::ALL.len(), COUNT);
        assert!(Priority::Top < Priority::Health);
        assert!(Priority::Editing < Priority::Background);
        assert_eq!(Compartment::Mail.priority(), Priority::Background);
        assert_eq!(Compartment::for_job("mail.send"), Compartment::Mail);
        assert_eq!(
            Compartment::for_job("engine.webhook"),
            Compartment::Webhooks
        );
        assert_eq!(
            Compartment::for_job("payments.apply"),
            Compartment::Payments
        );
        assert_eq!(Compartment::for_job("notes.digest"), Compartment::Jobs);
    }

    #[test]
    fn shares_follow_the_pool() {
        // CPUs + 4 on one CPU: five connections.
        assert_eq!(Compartment::Pages.pool_share(5), 4);
        assert_eq!(Compartment::Forms.pool_share(5), 2);
        assert_eq!(Compartment::Health.pool_share(5), 1);
        assert_eq!(Compartment::Pages.pool_share(32), 24);
        assert_eq!(Compartment::Mail.pool_share(32), 8);
        assert_eq!(Compartment::Mail.pool_share(1), 1);
        assert_eq!(Compartment::Mail.work_share(2), 1);
        assert_eq!(Compartment::Pages.work_share(2048), 1536);
        assert_eq!(Compartment::Forms.work_share(2048), 512);
    }

    #[test]
    fn repeated_failures_open_the_breaker_and_a_trial_closes_it() {
        let r = reg();
        let changes = Arc::new(Mutex::new(Vec::new()));
        let seen = changes.clone();
        r.on_change(move |ch| seen.lock().unwrap().push((ch.from, ch.to)));
        r.enable(Compartment::Forms);
        for _ in 0..3 {
            r.admit(Compartment::Forms)
                .unwrap()
                .finish(Outcome::Failure("boom".into()));
        }
        assert_eq!(r.state(Compartment::Forms), Some(State::Degraded));
        let e = r.admit(Compartment::Forms).err().unwrap();
        assert_eq!(e.why, Refusal::Degraded);
        // Other compartments are not touched.
        r.enable(Compartment::Pages);
        r.admit(Compartment::Pages)
            .unwrap()
            .finish(Outcome::Success);
        std::thread::sleep(Duration::from_millis(40));
        // One trial at a time.
        let t = r.admit(Compartment::Forms).unwrap();
        assert!(t.is_trial());
        assert!(r.admit(Compartment::Forms).is_err());
        t.finish(Outcome::Failure("still".into()));
        assert_eq!(r.state(Compartment::Forms), Some(State::Degraded));
        // The wait doubled (read from the refusal, not by sleeping half of
        // it: a loaded machine oversleeps).
        let e = r.admit(Compartment::Forms).err().unwrap();
        assert!(e.retry_after > Duration::from_millis(30), "{e:?}");
        std::thread::sleep(Duration::from_millis(70));
        r.admit(Compartment::Forms)
            .unwrap()
            .finish(Outcome::Success);
        assert_eq!(r.state(Compartment::Forms), Some(State::Up));
        assert_eq!(
            *changes.lock().unwrap(),
            vec![(State::Up, State::Degraded), (State::Degraded, State::Up)]
        );
    }

    #[test]
    fn a_few_failures_among_many_successes_do_not_trip() {
        let r = reg();
        r.enable(Compartment::Pages);
        for i in 0..40 {
            let t = r.admit(Compartment::Pages).unwrap();
            t.finish(if i % 10 == 0 {
                Outcome::Failure("x".into())
            } else {
                Outcome::Success
            });
        }
        assert_eq!(r.state(Compartment::Pages), Some(State::Up));
    }

    #[test]
    fn a_trial_whose_client_left_lets_the_next_one_try() {
        let r = reg();
        r.enable(Compartment::Api);
        for _ in 0..3 {
            r.admit(Compartment::Api)
                .unwrap()
                .finish(Outcome::Failure("x".into()));
        }
        std::thread::sleep(Duration::from_millis(40));
        drop(r.admit(Compartment::Api).unwrap());
        let t = r.admit(Compartment::Api).unwrap();
        assert!(t.is_trial());
        t.finish(Outcome::Success);
        assert_eq!(r.state(Compartment::Api), Some(State::Up));
    }

    #[test]
    fn a_switch_off_during_a_trial_is_not_undone_by_it() {
        let r = reg();
        r.enable(Compartment::Api);
        for _ in 0..3 {
            r.admit(Compartment::Api)
                .unwrap()
                .finish(Outcome::Failure("x".into()));
        }
        std::thread::sleep(Duration::from_millis(40));
        let t = r.admit(Compartment::Api).unwrap();
        assert!(t.is_trial());
        r.switch_off(Compartment::Api, "operator");
        t.finish(Outcome::Success);
        assert_eq!(r.state(Compartment::Api), Some(State::Off));
    }

    #[test]
    fn the_hold_stops_automatic_recovery_and_operators_bring_it_back() {
        let r = reg();
        r.enable(Compartment::Api);
        r.set_hold(true);
        for _ in 0..3 {
            r.admit(Compartment::Api)
                .unwrap()
                .finish(Outcome::Failure("x".into()));
        }
        assert_eq!(r.state(Compartment::Api), Some(State::Degraded));
        std::thread::sleep(Duration::from_millis(60));
        // The wait is over, but no trial while held.
        assert!(!r.would_admit(Compartment::Api));
        assert_eq!(
            r.admit(Compartment::Api).err().unwrap().why,
            Refusal::Degraded
        );
        // An operator brings it back.
        assert!(r.bring_back(Compartment::Api, "operator"));
        assert_eq!(r.state(Compartment::Api), Some(State::Up));
        assert!(!r.bring_back(Compartment::Api, "again"), "already up");
        // A switch-off is brought back too.
        r.switch_off(Compartment::Api, "operator");
        assert!(r.bring_back(Compartment::Api, "operator"));
        assert_eq!(r.state(Compartment::Api), Some(State::Up));
        r.set_hold(false);
        assert!(!r.held());
    }

    #[tokio::test]
    async fn the_hold_pauses_restarts_unless_an_operator_asks() {
        let r = reg();
        r.enable(Compartment::Forms);
        r.set_hold(true);
        r.start_failed(Compartment::Forms, "migrations");
        r.set_starter(Compartment::Forms, Arc::new(|| Box::pin(async { Ok(()) })));
        std::thread::sleep(Duration::from_millis(20));
        r.try_start(Compartment::Forms).await;
        assert_eq!(r.state(Compartment::Forms), Some(State::Off), "held");
        assert!(r.bring_back(Compartment::Forms, "operator"));
        r.try_start(Compartment::Forms).await;
        assert_eq!(r.state(Compartment::Forms), Some(State::Up));
    }

    #[test]
    fn shedding_refuses_the_lowest_priorities_first() {
        let r = reg();
        for c in Compartment::ALL {
            r.enable(c);
        }
        r.set_shed_floor(1);
        assert_eq!(r.admit(Compartment::Mail).err().unwrap().why, Refusal::Shed);
        assert!(r.admit(Compartment::Editing).is_ok());
        r.set_shed_floor(2);
        assert!(r.admit(Compartment::Editing).is_err());
        assert!(r.admit(Compartment::Pages).is_ok());
        r.set_shed_floor(MAX_SHED);
        assert!(r.admit(Compartment::SignIn).is_err());
        assert!(r.admit(Compartment::Health).is_ok());
        r.set_shed_floor(0);
        assert!(r.admit(Compartment::Mail).is_ok());
    }

    #[tokio::test]
    async fn held_back_by_the_host_visitors_queue_and_sign_in_and_editing_keep_their_share() {
        let r = reg();
        for c in Compartment::ALL {
            r.enable(c);
        }
        // Nominal: nobody queues.
        assert!(r.queue(Compartment::Pages).await.unwrap().is_none());
        r.set_host_level(9);
        assert_eq!(r.pressure().host, crate::supervisor::MAX_LEVEL);
        // Background jobs wait; editing and sign-in are not shed.
        assert_eq!(r.admit(Compartment::Mail).err().unwrap().why, Refusal::Shed);
        assert!(r.admit(Compartment::Editing).is_ok());
        for c in [
            Compartment::SignIn,
            Compartment::Editing,
            Compartment::Health,
        ] {
            assert!(r.queue(c).await.unwrap().is_none(), "{c}");
        }
        let places = r.host_places(crate::supervisor::MAX_LEVEL);
        assert!(places >= HOST_MIN_PLACES);
        assert!(places <= r.host_places(1));
        let mut held = Vec::new();
        for _ in 0..places {
            held.push(r.queue(Compartment::App).await.unwrap().unwrap());
        }
        // The next one waits, and gets the place given back.
        let next = async { r.queue(Compartment::Pages).await.map(|p| p.is_some()) };
        let give = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(r.pressure().waiting, 1);
            held.pop();
        };
        let (got, ()) = tokio::join!(next, give);
        assert!(got.unwrap());
        assert_eq!(r.pressure().waiting, 0);
        // Nothing given back: refused after the bounded wait.
        let start = Instant::now();
        held.push(r.queue(Compartment::Pages).await.unwrap().unwrap());
        let refused = r.queue(Compartment::Pages).await.err().unwrap();
        assert_eq!(refused.why, Refusal::Busy);
        assert!(start.elapsed() >= HOST_QUEUE_WAIT);
        // The host lets go: the waiting pass at once.
        let next = async { r.queue(Compartment::Pages).await.map(|p| p.is_some()) };
        let loosen = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            r.set_host_level(0);
        };
        let (got, ()) = tokio::join!(next, loosen);
        assert!(!got.unwrap());
        assert!(r.admit(Compartment::Mail).is_ok());
        drop(held);
        assert_eq!(r.gate.in_flight.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn the_visitors_queue_is_bounded() {
        let r = reg();
        r.enable(Compartment::Pages);
        r.set_host_level(1);
        let places = r.host_places(1);
        let mut held = Vec::new();
        for _ in 0..places {
            held.push(r.queue(Compartment::Pages).await.unwrap().unwrap());
        }
        let depth = places * HOST_QUEUE_DEPTH;
        let mut waiters = tokio::task::JoinSet::new();
        for _ in 0..depth {
            let r = r.clone();
            waiters.spawn(async move { r.queue(Compartment::Pages).await.map(|p| p.is_some()) });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(r.pressure().waiting, depth);
        // One over the depth is refused at once.
        let start = Instant::now();
        let over = r.queue(Compartment::Pages).await.err().unwrap();
        assert_eq!(over.why, Refusal::Busy);
        assert!(start.elapsed() < HOST_QUEUE_WAIT / 2);
        // The others after the wait.
        while let Some(got) = waiters.join_next().await {
            assert!(got.unwrap().is_err_and(|e| e.why == Refusal::Busy));
        }
        drop(held);
        assert_eq!(r.pressure().waiting, 0);
    }

    #[tokio::test]
    async fn the_host_watch_follows_the_published_file_and_a_missing_one_is_nominal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("share.json");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let share = crate::supervisor::SiteShare {
            at: now,
            level: 2,
            tightened: vec![crate::supervisor::Resource::Memory],
            since: now,
        };
        std::fs::write(&path, serde_json::to_vec(&share).unwrap()).unwrap();
        let r = reg();
        let _w = r.spawn_host_watch(path.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(r.pressure().host, 2);
        std::fs::remove_file(&path).unwrap();
        tokio::time::sleep(HOST_LOOK + Duration::from_millis(200)).await;
        assert_eq!(r.pressure().host, 0);
    }

    #[test]
    fn work_share_bounds_what_one_compartment_holds() {
        let r = Registry::new(8, 8, 4);
        r.enable(Compartment::Forms);
        let held: Vec<Ticket> = (0..2)
            .map(|_| r.admit(Compartment::Forms).unwrap())
            .collect();
        assert_eq!(
            r.admit(Compartment::Forms).err().unwrap().why,
            Refusal::Busy
        );
        r.enable(Compartment::Pages);
        assert!(r.admit(Compartment::Pages).is_ok());
        drop(held);
        assert!(r.admit(Compartment::Forms).is_ok());
    }

    #[tokio::test]
    async fn a_compartment_that_could_not_start_is_tried_again() {
        let r = reg();
        let ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let o = ok.clone();
        r.set_starter(
            Compartment::Payments,
            Arc::new(move || {
                let o = o.clone();
                Box::pin(async move {
                    if o.load(Ordering::Relaxed) {
                        Ok(())
                    } else {
                        Err("no key".to_string())
                    }
                })
            }),
        );
        r.start_failed(Compartment::Payments, "no key");
        assert_eq!(r.state(Compartment::Payments), Some(State::Off));
        assert_eq!(
            r.admit(Compartment::Payments).err().unwrap().why,
            Refusal::Off
        );
        let sup = r.spawn_supervisor();
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(r.state(Compartment::Payments), Some(State::Off));
        ok.store(true, Ordering::Relaxed);
        for _ in 0..50 {
            if r.state(Compartment::Payments) == Some(State::Up) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(r.state(Compartment::Payments), Some(State::Up));
        sup.abort();
    }

    #[test]
    fn operators_switch_compartments_off_and_on() {
        let r = reg();
        r.enable(Compartment::Search);
        r.switch_off(Compartment::Search, "maintenance");
        assert_eq!(r.state(Compartment::Search), Some(State::Off));
        let s = r.snapshot();
        assert!(s[0].manual);
        assert_eq!(s[0].reason.as_deref(), Some("maintenance"));
        r.switch_on(Compartment::Search, "done");
        assert_eq!(r.state(Compartment::Search), Some(State::Up));
    }

    #[test]
    fn nested_work_is_refused_while_its_compartment_is_degraded() {
        let r = reg();
        r.enable(Compartment::Search);
        let outer = Scope::new(Compartment::Pages, r.clone());
        let fail = || -> anyhow::Result<()> { anyhow::bail!("index broken") };
        on_thread(Some(outer), || {
            for _ in 0..3 {
                assert!(nested(Compartment::Search, fail).is_err());
            }
            let e = nested(Compartment::Search, || Ok(())).unwrap_err();
            let u = unavailable_in(e.as_ref()).expect("refused");
            assert_eq!(u.compartment, Compartment::Search);
        });
        // Outside a compartment (a build) it just runs.
        assert!(nested(Compartment::Search, || Ok(1)).is_ok());
    }

    #[test]
    fn the_unavailable_page_is_complete() {
        let p = unavailable_page(Compartment::SignIn, 30);
        assert!(p.starts_with("<!doctype html>"));
        assert!(p.contains("<html lang=\"en\" dir=\"ltr\">"));
        assert!(p.contains("<title>Temporarily unavailable</title>"));
        assert!(p.contains("<main>") && p.contains("<h1>"));
        assert!(p.contains("Signing in is not available"));
        assert!(p.contains("about 30 seconds"));
        let r = unavailable_response(Compartment::Api, Duration::from_millis(1500), true);
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(r.headers()[header::RETRY_AFTER], "2");
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    }

    /// The docs show the page as it is (`docs/static/examples/`), which is
    /// how `scripts/check-a11y.sh` checks it with TagCheck and axe.
    /// `HAMMERWRIGHT_BLESS=1` writes it again.
    #[test]
    fn the_docs_copy_of_the_unavailable_page_is_current() {
        let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/static");
        if !docs.is_dir() {
            return;
        }
        let file = docs.join("examples/temporarily-unavailable.html");
        let want = unavailable_page(Compartment::Search, 30);
        if std::env::var_os("HAMMERWRIGHT_BLESS").is_some() {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, &want).unwrap();
        }
        let got = std::fs::read_to_string(&file).unwrap_or_default();
        assert_eq!(
            got,
            want,
            "{} is out of date: run this test with HAMMERWRIGHT_BLESS=1",
            file.display()
        );
    }

    #[tokio::test]
    async fn a_guarded_route_that_panics_ends_that_request_only() {
        use tower::ServiceExt as _;
        let r = reg();
        let app = guard(
            Router::new()
                .route(
                    "/boom",
                    axum::routing::get(|| async {
                        if true {
                            panic!("handler bug");
                        }
                        "never"
                    }),
                )
                .route("/fine", axum::routing::get(|| async { "fine" })),
            &r,
            Compartment::App,
        );
        let get = |p: &str| {
            axum::http::Request::get(p)
                .body(axum::body::Body::empty())
                .unwrap()
        };
        let resp = app.clone().oneshot(get("/boom")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let resp = app.clone().oneshot(get("/fine")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        for _ in 0..3 {
            let _ = app.clone().oneshot(get("/boom")).await.unwrap();
        }
        assert_eq!(r.state(Compartment::App), Some(State::Degraded));
        let resp = app.clone().oneshot(get("/fine")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(resp.headers().contains_key(header::RETRY_AFTER));
        tokio::time::sleep(Duration::from_millis(40)).await;
        let resp = app.clone().oneshot(get("/fine")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(r.state(Compartment::App), Some(State::Up));
    }

    #[tokio::test]
    async fn a_guarded_route_past_its_deadline_is_ended() {
        use tower::ServiceExt as _;
        let r = reg();
        let app = guard(
            Router::new().route(
                "/slow",
                axum::routing::get(|| async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    "late"
                }),
            ),
            &r,
            Compartment::Api,
        );
        r.set_deadline(Compartment::Api, Duration::from_millis(20));
        let t0 = Instant::now();
        let resp = app
            .oneshot(
                axum::http::Request::get("/slow")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "application/json");
    }

    #[tokio::test]
    async fn the_monitor_sheds_under_a_standing_queue() {
        let r = reg();
        let m = r.spawn_monitor();
        for _ in 0..30 {
            r.note_wait(Duration::from_millis(400));
            tokio::time::sleep(Duration::from_millis(50)).await;
            if r.shed_level() >= 2 {
                break;
            }
        }
        assert!(r.shed_level() >= 1, "{:?}", r.pressure());
        m.abort();
    }
}
