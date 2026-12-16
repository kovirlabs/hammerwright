//! Workers: claim, run, retry, reap, schedule, shut down.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use engine_core::compartments::{self, Compartment, Outcome as Verdict, Registry, Ticket};
use engine_db::Db;
use tokio::sync::Semaphore;
use tokio::task::{AbortHandle, JoinSet};

use crate::config::{JobsConfig, Schedule};
use crate::sql;
use crate::{Handlers, JobContext, backoff_seconds};
use engine_db::Db as Pool;

/// How workers behave; usually from [`JobsConfig`].
#[derive(Debug, Clone)]
pub struct WorkerOptions {
    /// Unique per worker pool; stored in `locked_by`.
    pub id: String,
    pub concurrency: usize,
    pub poll: Duration,
    pub lease: Duration,
    pub grace: Duration,
    pub retry_base_seconds: f64,
    pub retry_max_seconds: f64,
    pub timeout: Duration,
    pub schedules: Vec<Schedule>,
    /// The server's compartments: each job runs in its kind's compartment
    /// (`Compartment::for_job`), within that compartment's share of the
    /// workers and of the pool; a degraded, off or shed compartment's jobs
    /// wait in the queue (claimed again after its breaker's wait, one as
    /// the trial). `None`: every job runs as it comes.
    pub compartments: Option<Arc<Registry>>,
    /// The publish leader lock (`engine serve` with several engine
    /// processes on one database): jobs of `leader_kinds` (publishing and
    /// the Site maintenance page's runs) are claimed only while this
    /// process leads, so they run on the publishing process and never on
    /// two at once. `None`: every kind is claimed.
    pub leader: Option<engine_db::leader::Leader>,
    pub leader_kinds: Vec<String>,
}

impl WorkerOptions {
    pub fn from_config(cfg: &JobsConfig) -> Result<Self> {
        Ok(WorkerOptions {
            id: worker_id(),
            concurrency: cfg.workers,
            poll: cfg.poll(),
            lease: cfg.lease(),
            grace: cfg.grace(),
            retry_base_seconds: cfg.retry_base_seconds,
            retry_max_seconds: cfg.retry_max_seconds,
            timeout: Duration::from_secs_f64(cfg.timeout_seconds),
            schedules: cfg.schedules()?,
            compartments: None,
            leader: None,
            leader_kinds: Vec::new(),
        })
    }
}

/// `<host>-<pid>-<n>`: unique among the workers sharing a database.
pub fn worker_id() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let host = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "worker".into());
    format!(
        "{host}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    )
}

fn jitter() -> f64 {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    f64::from(n % 1000) / 1000.0
}

#[derive(sqlx::FromRow)]
struct Claimed {
    id: i64,
    kind: String,
    payload: sqlx::types::Json<serde_json::Value>,
    attempts: i32,
    max_attempts: i32,
}

type InFlight = Arc<Mutex<BTreeMap<i64, AbortHandle>>>;

/// Run workers until `shutdown` resolves, then finish or release running
/// jobs (see the crate docs). Returns early only if the database is
/// unusable at start.
pub async fn run(
    db: Db,
    handlers: Handlers,
    opts: WorkerOptions,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<()> {
    let pool = db.clone();
    let kinds = handlers.kinds();
    sync_schedules(&pool, &opts.schedules).await?;
    let mut listener = match db.pg_listener().await {
        Ok(mut l) => match l.listen("engine_jobs").await {
            Ok(()) => Some(l),
            Err(e) => {
                eprintln!("jobs: LISTEN failed ({e}); polling only");
                None
            }
        },
        Err(e) => {
            eprintln!("jobs: LISTEN connection failed ({e}); polling only");
            None
        }
    };
    let handlers = Arc::new(handlers);
    let opts = Arc::new(opts);
    let permits = Arc::new(Semaphore::new(opts.concurrency));
    let in_flight: InFlight = Arc::default();
    let mut running: JoinSet<()> = JoinSet::new();
    let housekeeping_every =
        (opts.lease / 3).clamp(Duration::from_millis(200), Duration::from_secs(5));
    let mut last_housekeeping: Option<Instant> = None;
    let mut last_schedule: Option<Instant> = None;
    tokio::pin!(shutdown);

    loop {
        // A sleeping database is not polled (that would keep it awake or
        // wake it); its watchdog wakes it when a job is due.
        if pool.health().is_asleep() {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = pool.health().wait_up() => {}
            }
            continue;
        }
        // Polling is background work: it does not count as use.
        engine_db::sleep::quietly(async {
            if last_housekeeping.is_none_or(|t| t.elapsed() >= housekeeping_every) {
                last_housekeeping = Some(Instant::now());
                if let Err(e) = reap(&pool, opts.retry_base_seconds, opts.retry_max_seconds).await {
                    eprintln!("jobs: checking leases: {e:#}");
                }
            }
            if !opts.schedules.is_empty() && last_schedule.is_none_or(|t| t.elapsed() >= opts.poll)
            {
                last_schedule = Some(Instant::now());
                if let Err(e) = tick_schedules(&pool).await {
                    eprintln!("jobs: schedules: {e:#}");
                }
            }
            // Claim as many due jobs as there are free slots (of the
            // kinds whose compartment takes work now).
            while let Ok(permit) = permits.clone().try_acquire_owned() {
                let allowed = admitted_kinds(&opts, &kinds);
                if allowed.is_empty() {
                    break;
                }
                match claim(&pool, &opts, &allowed).await {
                    Ok(Some(job)) => {
                        let Some(ticket) = admit(&pool, &opts, &job).await else {
                            break;
                        };
                        let (pool, opts, handlers, in_flight) = (
                            pool.clone(),
                            opts.clone(),
                            handlers.clone(),
                            in_flight.clone(),
                        );
                        running.spawn(async move {
                            run_one(&pool, &opts, &handlers, &in_flight, job, ticket).await;
                            drop(permit);
                        });
                    }
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("jobs: claiming: {e:#}");
                        break;
                    }
                }
            }
        })
        .await;
        let next_tick = opts.poll.min(housekeeping_every);
        tokio::select! {
            _ = &mut shutdown => break,
            n = async {
                match listener.as_mut() {
                    Some(l) => l.recv().await.map(|_| ()),
                    None => std::future::pending().await,
                }
            } => {
                if let Err(e) = n {
                    if !pool.health().is_down() {
                        eprintln!("jobs: notification connection: {e}");
                    }
                    tokio::time::sleep(opts.poll).await;
                }
            }
            _ = tokio::time::sleep(next_tick) => {}
            Some(_) = running.join_next(), if !running.is_empty() => {}
        }
    }

    // Shutdown: no more claims; let running jobs finish within the grace
    // period, then stop them and give them back to the queue.
    if !running.is_empty() {
        eprintln!(
            "jobs: waiting up to {:.0} s for {} running job(s)",
            opts.grace.as_secs_f64(),
            running.len()
        );
    }
    let deadline = tokio::time::sleep(opts.grace);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            r = running.join_next() => if r.is_none() { break },
            _ = &mut deadline => {
                let left: Vec<(i64, AbortHandle)> = std::mem::take(
                    &mut *in_flight.lock().unwrap_or_else(|p| p.into_inner()),
                ).into_iter().collect();
                running.abort_all();
                for (id, handle) in left {
                    handle.abort();
                    if let Err(e) = release(&pool, &opts.id, id).await {
                        eprintln!("jobs: releasing job {id}: {e:#}");
                    } else {
                        eprintln!("jobs: job {id} stopped at shutdown; queued again");
                    }
                }
                break;
            }
        }
    }
    Ok(())
}

/// The kinds whose compartment would take a job now (all of them without
/// compartments).
/// Without the leader lock, none of `leader_kinds`.
fn admitted_kinds(opts: &WorkerOptions, kinds: &[String]) -> Vec<String> {
    let following = opts.leader.as_ref().is_some_and(|l| !l.is_leader());
    kinds
        .iter()
        .filter(|k| !(following && opts.leader_kinds.contains(k)))
        .filter(|k| {
            opts.compartments
                .as_ref()
                .is_none_or(|reg| reg.would_admit(Compartment::for_job(k)))
        })
        .cloned()
        .collect()
}

/// Admission of a claimed job to its compartment; refused (it filled up
/// or degraded since), the job goes back to the queue unchanged.
async fn admit(pool: &Pool, opts: &WorkerOptions, job: &Claimed) -> Option<Option<Ticket>> {
    let Some(reg) = &opts.compartments else {
        return Some(None);
    };
    match reg.admit(Compartment::for_job(&job.kind)) {
        Ok(t) => Some(Some(t)),
        Err(_) => {
            if let Err(e) = release(pool, &opts.id, job.id).await {
                eprintln!("jobs: giving job {} back: {e:#}", job.id);
            }
            None
        }
    }
}

async fn claim(pool: &Pool, opts: &WorkerOptions, kinds: &[String]) -> Result<Option<Claimed>> {
    let mut tx = pool.begin_relaxed().await?;
    let job = sql::CLAIM
        .bind(opts.id.as_str())
        .bind(opts.lease.as_secs_f64())
        .bind(kinds)
        .fetch_optional(&mut tx)
        .await?;
    tx.commit().await?;
    Ok(job)
}

/// Jobs running in this process (all workers), for the idle exit.
static RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many jobs this process is running now.
pub fn running() -> usize {
    RUNNING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Aborts its task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Running;

impl Running {
    fn start() -> Running {
        RUNNING.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

async fn run_one(
    pool: &Pool,
    opts: &WorkerOptions,
    handlers: &Handlers,
    in_flight: &InFlight,
    job: Claimed,
    ticket: Option<Ticket>,
) -> Outcome {
    let _running = Running::start();
    let ctx = JobContext {
        id: job.id,
        kind: job.kind.clone(),
        payload: job.payload.0,
        attempt: job.attempts,
        max_attempts: job.max_attempts,
        scrub: Default::default(),
    };
    let Some(handler) = handlers.get(&job.kind).cloned() else {
        // Not claimable (kinds are filtered), but be safe.
        let _ = fail(pool, opts, job.id, job.attempts, "no handler for this kind").await;
        return Outcome::Failed(job.id, job.kind, "no handler for this kind".into());
    };
    // In its compartment: its queries take that compartment's pool share.
    let run = handler(ctx.clone());
    let task = match &opts.compartments {
        Some(reg) => {
            let c = Compartment::for_job(&job.kind);
            #[cfg(all(feature = "fault-injection", debug_assertions))]
            let run = {
                let fault = reg.fault(c);
                let wait = opts.timeout * 2;
                Box::pin(async move {
                    use engine_core::compartments::Fault;
                    match fault {
                        Some(Fault::Panic) => panic!("injected panic in {c}"),
                        Some(Fault::Timeout) => tokio::time::sleep(wait).await,
                        _ => {}
                    }
                    let r = run.await;
                    // Work that made no query: the fault reaches it at its
                    // boundary, as the error it would have hit.
                    match fault {
                        Some(f @ (Fault::DbError | Fault::ExhaustPool)) if r.is_ok() => {
                            Err(anyhow::anyhow!("{} (an injected fault)", f.name()))
                        }
                        _ => r,
                    }
                })
            };
            tokio::spawn(compartments::within(c, reg.clone(), run))
        }
        None => tokio::spawn(run),
    };
    in_flight
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(job.id, task.abort_handle());

    // Heartbeat: keep the lease while the handler runs. Stopped when this
    // run ends, however it ends (also when it is aborted at shutdown).
    let _hb = AbortOnDrop({
        let pool = pool.clone();
        let id = opts.id.clone();
        let lease = opts.lease;
        let job_id = job.id;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(lease / 3).await;
                match heartbeat(&pool, job_id, &id, lease).await {
                    Ok(0) => {
                        eprintln!("jobs: job {job_id} lost its lease (taken back by the queue)");
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => eprintln!("jobs: heartbeat for job {job_id}: {e}"),
                }
            }
        })
    });

    let abort = task.abort_handle();
    let outcome = match tokio::time::timeout(opts.timeout, task).await {
        Ok(Ok(Ok(()))) => Ok(()),
        Ok(Ok(Err(e))) => Err(format!("{e:#}")),
        Ok(Err(join)) if join.is_panic() => Err("the handler panicked".to_string()),
        Ok(Err(_)) => Err("stopped".to_string()),
        Err(_) => {
            // Ended, not left running on its own (DECISIONS.md,
            // "Compartments: the core").
            abort.abort();
            Err(format!(
                "timed out after {:.1} s",
                opts.timeout.as_secs_f64()
            ))
        }
    };
    drop(_hb);
    in_flight
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&job.id);
    if let Some(t) = ticket {
        t.finish(match &outcome {
            Ok(()) => Verdict::Success,
            Err(m) => Verdict::Failure(m.clone()),
        });
    }
    let res = match &outcome {
        Ok(()) => finish(pool, &opts.id, job.id, ctx.scrubbed()).await,
        Err(msg) => {
            if job.attempts >= job.max_attempts {
                eprintln!("jobs: job {} ({}) failed for good: {msg}", job.id, job.kind);
            } else {
                eprintln!(
                    "jobs: job {} ({}) failed (attempt {}/{}), will retry: {msg}",
                    job.id, job.kind, job.attempts, job.max_attempts
                );
            }
            fail(pool, opts, job.id, job.attempts, msg).await
        }
    };
    if let Err(e) = res {
        eprintln!("jobs: recording the result of job {}: {e:#}", job.id);
    } else if let (Err(msg), Some(hook)) = (&outcome, handlers.dead_hook())
        && job.attempts >= job.max_attempts
    {
        hook(crate::DeadJob {
            id: job.id,
            kind: job.kind.clone(),
            error: msg.clone(),
        })
        .await;
    }
    match outcome {
        Ok(()) => Outcome::Done(job.id, job.kind),
        Err(msg) => Outcome::Failed(job.id, job.kind, msg),
    }
}

/// How one run of a job ended.
enum Outcome {
    Done(i64, String),
    Failed(i64, String, String),
}

/// What [`run_pending`] ran.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ran {
    /// `(id, kind)` of the jobs that succeeded, in the order they ran.
    pub done: Vec<(i64, String)>,
    /// `(id, kind, error)` of the attempts that failed (queued again with
    /// backoff, or dead after the last attempt).
    pub failed: Vec<(i64, String, String)>,
}

/// Run every job that is due now, one at a time, on this task, until none
/// is left (jobs they queue for now run too); a failed attempt is retried
/// later, as by the workers, so it is not run again here. The same claim,
/// lease, timeout and result bookkeeping as [`run`]: for tests (the test
/// client's `run_jobs`) and one-off runs.
pub async fn run_pending(db: &Db, handlers: &Handlers, opts: &WorkerOptions) -> Result<Ran> {
    let kinds = handlers.kinds();
    let in_flight: InFlight = Arc::default();
    let mut ran = Ran::default();
    loop {
        let allowed = admitted_kinds(opts, &kinds);
        if allowed.is_empty() {
            break;
        }
        let Some(job) = claim(db, opts, &allowed).await? else {
            break;
        };
        let Some(ticket) = admit(db, opts, &job).await else {
            break;
        };
        match run_one(db, opts, handlers, &in_flight, job, ticket).await {
            Outcome::Done(id, kind) => ran.done.push((id, kind)),
            Outcome::Failed(id, kind, e) => ran.failed.push((id, kind, e)),
        }
    }
    Ok(ran)
}

/// Renew a lease; the number of rows touched (0: the lease was lost).
async fn heartbeat(pool: &Pool, job: i64, worker: &str, lease: Duration) -> Result<u64> {
    let mut tx = pool.begin_relaxed().await?;
    let n = sql::HEARTBEAT
        .bind(job)
        .bind(worker)
        .bind(lease.as_secs_f64())
        .execute(&mut tx)
        .await?;
    tx.commit().await?;
    Ok(n)
}

async fn finish(pool: &Pool, worker: &str, id: i64, scrub: bool) -> Result<()> {
    let mut tx = pool.begin_relaxed().await?;
    sql::FINISH
        .bind(id)
        .bind(worker)
        .bind(scrub)
        .execute(&mut tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

async fn fail(pool: &Pool, opts: &WorkerOptions, id: i64, attempt: i32, msg: &str) -> Result<()> {
    let wait = backoff_seconds(
        opts.retry_base_seconds,
        opts.retry_max_seconds,
        attempt,
        jitter(),
    );
    let msg: String = msg.chars().take(2000).collect();
    let mut tx = pool.begin_relaxed().await?;
    sql::FAIL
        .bind(id)
        .bind(opts.id.as_str())
        .bind(wait)
        .bind(msg)
        .execute(&mut tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Put back jobs whose worker stopped renewing the lease (crashed, killed
/// or cut off). Counts as a failed attempt.
async fn reap(pool: &Pool, base: f64, max: f64) -> Result<()> {
    let mut tx = pool.begin_relaxed().await?;
    let rows: Vec<(i64, String)> = sql::REAP.bind(base).bind(max).fetch_all(&mut tx).await?;
    tx.commit().await?;
    for (id, status) in rows {
        eprintln!("jobs: job {id} lost its worker (lease expired); now {status}");
    }
    Ok(())
}

/// Give a job stopped at shutdown back to the queue. Bookkeeping like a
/// claim or a result, so it commits without waiting for the disk
/// (`begin_relaxed`): lost in a crash, the job is still taken back when its
/// lease runs out. A synchronous commit here made a shutdown wait for the
/// write-ahead log's `fdatasync`, which takes several seconds now and then
/// on a busy disk (DECISIONS.md, "Test client and factories", the flaky
/// shutdown test).
async fn release(pool: &Pool, worker: &str, id: i64) -> Result<()> {
    let mut tx = pool.begin_relaxed().await?;
    sql::RELEASE.bind(id).bind(worker).execute(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

/// Make the schedule table match the configuration (a changed interval
/// starts counting from now).
async fn sync_schedules(pool: &Pool, schedules: &[Schedule]) -> Result<()> {
    let mut tx = pool.begin().await?;
    let names: Vec<String> = schedules.iter().map(|s| s.name.clone()).collect();
    sql::DROP_SCHEDULES.bind(names).execute(&mut tx).await?;
    for s in schedules {
        let every = i32::try_from(s.every.as_secs()).unwrap_or(i32::MAX);
        sql::UPSERT_SCHEDULE
            .bind(s.name.as_str())
            .bind(s.kind.as_str())
            .bind(&s.payload)
            .bind(every)
            .execute(&mut tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Enqueue every due schedule once (across processes: the rows are locked
/// and skipped by others).
async fn tick_schedules(pool: &Pool) -> Result<()> {
    let mut tx = pool.begin().await?;
    type Due = (String, String, sqlx::types::Json<serde_json::Value>);
    let due: Vec<Due> = sql::DUE_SCHEDULES.q().fetch_all(&mut tx).await?;
    for (_, kind, payload) in &due {
        crate::Jobs::enqueue_in(&mut tx, kind, payload.0.clone(), &Default::default()).await?;
    }
    tx.commit().await?;
    Ok(())
}
