//! The allocator of a long-running server: arenas sized from the CPUs this
//! process may use, and freed memory handed back when the server goes idle.
//!
//! glibc gives each thread that allocates concurrently an arena of its own,
//! up to eight per *online* CPU: in a one-CPU container on a 24-CPU host,
//! up to 192. A load test spreads a burst of short-lived allocations over
//! dozens of threads and arenas, and when it is over the freed memory stays
//! with them, fragmented: the benchmark's engine went from 4 MiB of heap at
//! start to 30-50 MiB after its load tests and stayed there. Two remedies,
//! neither costing anything while requests are being served:
//!
//! * [`tune`] caps the arenas at eight per CPU the process may use (glibc's
//!   own rule, applied to the right count), before any thread starts;
//! * [`trim_when_idle`] returns free memory to the system (`malloc_trim`)
//!   once requests stop: checked every [`IDLE_CHECK`], it trims after a
//!   quiet interval that followed a busy one, so a steady load never pays
//!   for it and a server that stays quiet is trimmed once.
//!
//! The static musl release binaries use another allocator, which `engine-cli`
//! registers with [`set_allocator`]. It has a heap per thread and no arenas,
//! so there is nothing to cap; the idle trim runs its `collect` on every
//! async worker, since a thread can only hand back its own free memory.
//!
//! Other platforms and allocators: both are no-ops.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

static REQUESTS: AtomicU64 = AtomicU64::new(0);

/// How often the server checks whether it has gone quiet (a quiet interval
/// of this length after a busy one triggers a trim).
pub const IDLE_CHECK: Duration = Duration::from_secs(10);

/// Count a request (for idle detection).
pub fn note_request() {
    REQUESTS.fetch_add(1, Ordering::Relaxed);
}

/// Requests counted so far (for idle detection elsewhere: the idle exit).
pub fn requests() -> u64 {
    REQUESTS.load(Ordering::Relaxed)
}

/// An allocator the binary set as its global allocator instead of the C
/// library's (`engine-cli` on musl).
pub struct Allocator {
    /// Its name, for `engine doctor`.
    pub name: &'static str,
    /// Return the calling thread's free memory, and what ended threads left
    /// behind, to the system.
    pub collect: fn(),
}

static CHOSEN: OnceLock<Allocator> = OnceLock::new();

/// Say which allocator the binary uses. Call first thing in `main`; a
/// second call is ignored.
pub fn set_allocator(a: Allocator) {
    let _ = CHOSEN.set(a);
}

/// The allocator's arenas under [`tune`]'s cap and why, for `engine doctor`.
pub fn describe(arenas: usize) -> (String, String) {
    if let Some(a) = CHOSEN.get() {
        (
            "none".into(),
            format!(
                "{}: a heap per thread, nothing to cap; freed memory goes back when idle",
                a.name
            ),
        )
    } else if cfg!(all(target_os = "linux", target_env = "gnu")) {
        (
            arenas.to_string(),
            "auto: eight per CPU (glibc's rule, on the CPUs this process may use)".into(),
        )
    } else {
        (
            "none".into(),
            "the C library's own allocator: no arena cap and no idle trim here".into(),
        )
    }
}

/// Cap the allocator's arenas at `arenas`. Call before starting threads.
pub fn tune(arenas: usize) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: mallopt only sets an allocator parameter.
    unsafe {
        let _ = libc::mallopt(libc::M_ARENA_MAX, arenas.clamp(1, 1024) as libc::c_int);
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let _ = arenas;
}

/// Hand free memory back to the system now (with a registered allocator:
/// this thread's). Returns whether any was.
pub fn release() -> bool {
    if let Some(a) = CHOSEN.get() {
        (a.collect)();
        return true;
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim walks the allocator's own free lists.
    unsafe {
        libc::malloc_trim(0) == 1
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    false
}

/// Run `collect` once on every async worker. Each task holds its worker
/// until all have arrived, so no worker takes two; a worker busy with
/// something else is waited for at most `LONGEST`, and only on an idle
/// server.
async fn collect_on_workers(collect: fn()) {
    const LONGEST: Duration = Duration::from_millis(50);
    let workers = tokio::runtime::Handle::current().metrics().num_workers();
    let arrived = Arc::new(AtomicUsize::new(0));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..workers {
        let arrived = arrived.clone();
        tasks.spawn(async move {
            let start = std::time::Instant::now();
            arrived.fetch_add(1, Ordering::Relaxed);
            while arrived.load(Ordering::Relaxed) < workers && start.elapsed() < LONGEST {
                std::thread::sleep(Duration::from_millis(1));
            }
            collect();
        });
    }
    while tasks.join_next().await.is_some() {}
}

/// Whether to trim now: requests came in the interval before this one and
/// none since.
fn quiet_after_busy(before: u64, last: u64, now: u64) -> bool {
    now == last && last != before
}

/// Every `every`, release free memory if the server has gone quiet after
/// serving (runs until the task is dropped).
pub async fn trim_when_idle(every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.tick().await;
    let mut before = REQUESTS.load(Ordering::Relaxed);
    let mut last = before;
    loop {
        tick.tick().await;
        let now = REQUESTS.load(Ordering::Relaxed);
        if quiet_after_busy(before, last, now) {
            if let Some(a) = CHOSEN.get() {
                collect_on_workers(a.collect).await;
            }
            // Off the async threads: it can take a few milliseconds.
            let _ = tokio::task::spawn_blocking(release).await;
            // Trimmed: wait for the next busy spell.
            before = now;
        } else {
            before = last;
        }
        last = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_once_after_a_busy_spell() {
        // (before, last, now): busy then quiet → trim; quiet then quiet →
        // not again; busy → no.
        assert!(quiet_after_busy(0, 5, 5));
        assert!(!quiet_after_busy(5, 5, 5));
        assert!(!quiet_after_busy(5, 5, 9));
        assert!(!quiet_after_busy(0, 0, 0));
    }

    #[test]
    fn collects_once_on_every_worker() {
        static SEEN: std::sync::Mutex<Vec<std::thread::ThreadId>> =
            std::sync::Mutex::new(Vec::new());
        fn collect() {
            SEEN.lock().unwrap().push(std::thread::current().id());
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .build()
            .unwrap();
        rt.block_on(async { tokio::spawn(collect_on_workers(collect)).await.unwrap() });
        // One call per worker; on a starved machine a worker may come too
        // late and another take its turn, so the threads are not counted.
        assert_eq!(SEEN.lock().unwrap().len(), 4);
    }

    #[test]
    fn describes_the_allocator_in_use() {
        let (value, why) = describe(32);
        if cfg!(all(target_os = "linux", target_env = "gnu")) {
            assert_eq!(value, "32");
            assert!(why.contains("glibc"), "{why}");
        } else {
            assert_eq!(value, "none");
        }
    }

    #[test]
    fn tune_and_release_are_safe_to_call() {
        tune(8);
        let v: Vec<Vec<u8>> = (0..1000).map(|i| vec![0u8; 1000 + i]).collect();
        drop(v);
        release();
    }
}
