//! Rate-limit counters: token buckets behind [`CounterStore`], kept in
//! memory so the limits hold without PostgreSQL. A later store can share
//! the buckets between edge nodes behind the same trait.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hash};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// What a bucket counts: a client network, or a request key (a header
/// value, hashed so the edge never keeps it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Subject {
    Net(IpAddr),
    Key(u64),
}

/// One bucket: the rule that owns it (its place in the pipeline) and what
/// it counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CounterKey {
    pub rule: u16,
    pub subject: Subject,
}

/// A token bucket's shape: `burst` tokens, refilled at `per_second`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limit {
    pub per_second: f64,
    pub burst: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Take {
    Allowed,
    /// Empty; the next token comes in about this many seconds.
    Limited {
        retry_after: u32,
    },
}

/// The store cannot say: the stage's `fail` mode decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// Every slot holds a live bucket; a new subject cannot be counted.
    Full,
    Unavailable(String),
}

pub trait CounterStore: Send + Sync {
    /// Take one token from `key`'s bucket.
    fn take(&self, key: CounterKey, limit: Limit, now: Instant) -> Result<Take, StoreError>;
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn level(&self, limit: Limit, now: Instant) -> f64 {
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        (self.tokens + dt * limit.per_second).min(f64::from(limit.burst))
    }
}

struct Shard {
    buckets: HashMap<CounterKey, (Bucket, Limit)>,
    swept: Option<Instant>,
    /// Tokens taken here since the last [`MemoryStore::drain_taken`], for
    /// the peers (only kept when the store is shared). Under the shard's
    /// own lock, so sharing adds no lock to a request.
    taken: HashMap<CounterKey, u32>,
}

const SHARDS: usize = 16;
/// A full shard is swept for refilled buckets at most this often, so a
/// flood of new addresses cannot make every request scan the shard.
const SWEEP_EVERY: Duration = Duration::from_secs(1);

/// The in-memory store: sharded maps under short locks, bounded in size. A
/// bucket that has refilled to its burst is the same as no bucket, so it is
/// dropped when space is needed.
pub struct MemoryStore {
    shards: Vec<Mutex<Shard>>,
    per_shard: usize,
    hasher: std::collections::hash_map::RandomState,
    record: bool,
}

impl MemoryStore {
    /// A store holding at most about `capacity` buckets.
    pub fn new(capacity: usize) -> Self {
        Self::build(capacity, false)
    }

    /// A store that also notes every token taken, for
    /// [`MemoryStore::drain_taken`] (the shared store sends them to peers).
    pub fn recording(capacity: usize) -> Self {
        Self::build(capacity, true)
    }

    fn build(capacity: usize, record: bool) -> Self {
        let per_shard = capacity.div_ceil(SHARDS).max(1);
        MemoryStore {
            shards: (0..SHARDS)
                .map(|_| {
                    Mutex::new(Shard {
                        buckets: HashMap::new(),
                        swept: None,
                        taken: HashMap::new(),
                    })
                })
                .collect(),
            per_shard,
            hasher: Default::default(),
            record,
        }
    }

    fn shard(&self, key: &CounterKey) -> Result<std::sync::MutexGuard<'_, Shard>, StoreError> {
        self.shards[(self.hasher.hash_one(key) as usize) % SHARDS]
            .lock()
            .map_err(|_| StoreError::Unavailable("counter shard poisoned".into()))
    }

    /// Takes the tokens noted since the last call, shard by shard (each
    /// lock held only to swap the map out).
    pub fn drain_taken(&self) -> Vec<(CounterKey, u32)> {
        let mut out = Vec::new();
        for s in &self.shards {
            let taken = match s.lock() {
                Ok(mut s) if !s.taken.is_empty() => std::mem::take(&mut s.taken),
                _ => continue,
            };
            out.extend(taken);
        }
        out
    }

    /// Spends `n` tokens a peer took from `key`'s bucket. The level may go
    /// below zero (down to minus the burst), so what the doors together let
    /// through over the limit is paid back before this door lets more in.
    /// A new subject in a full shard is not counted (the peer did).
    pub fn debit(&self, key: CounterKey, n: u32, limit: Limit, now: Instant) {
        let Ok(mut shard) = self.shard(&key) else {
            return;
        };
        if !shard.buckets.contains_key(&key) && shard.buckets.len() >= self.per_shard {
            return;
        }
        let (bucket, _) = shard.buckets.entry(key).or_insert((
            Bucket {
                tokens: f64::from(limit.burst),
                at: now,
            },
            limit,
        ));
        let floor = -f64::from(limit.burst);
        *bucket = Bucket {
            tokens: (bucket.level(limit, now) - f64::from(n)).max(floor),
            at: now,
        };
    }

    /// Buckets held now (for tests and the status line).
    pub fn len(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.lock().map(|s| s.buckets.len()).unwrap_or(0))
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl CounterStore for MemoryStore {
    fn take(&self, key: CounterKey, limit: Limit, now: Instant) -> Result<Take, StoreError> {
        let mut shard = self.shard(&key)?;
        if !shard.buckets.contains_key(&key) && shard.buckets.len() >= self.per_shard {
            if shard
                .swept
                .is_some_and(|t| now.saturating_duration_since(t) < SWEEP_EVERY)
            {
                return Err(StoreError::Full);
            }
            shard
                .buckets
                .retain(|_, (b, l)| b.level(*l, now) < f64::from(l.burst));
            shard.swept = Some(now);
            if shard.buckets.len() >= self.per_shard {
                return Err(StoreError::Full);
            }
        }
        let (bucket, held) = shard.buckets.entry(key).or_insert((
            Bucket {
                tokens: f64::from(limit.burst),
                at: now,
            },
            limit,
        ));
        *held = limit;
        let level = bucket.level(limit, now);
        if level >= 1.0 {
            *bucket = Bucket {
                tokens: level - 1.0,
                at: now,
            };
            if self.record {
                *shard.taken.entry(key).or_insert(0) += 1;
            }
            Ok(Take::Allowed)
        } else {
            *bucket = Bucket {
                tokens: level,
                at: now,
            };
            let wait = if limit.per_second > 0.0 {
                ((1.0 - level) / limit.per_second).ceil()
            } else {
                3600.0
            };
            Ok(Take::Limited {
                retry_after: (wait as u32).max(1),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u8) -> CounterKey {
        CounterKey {
            rule: 0,
            subject: Subject::Net(IpAddr::from([192, 0, 2, n])),
        }
    }

    #[test]
    fn a_bucket_bursts_then_refills() {
        let s = MemoryStore::new(64);
        let lim = Limit {
            per_second: 2.0,
            burst: 3,
        };
        let t = Instant::now();
        for _ in 0..3 {
            assert_eq!(s.take(key(1), lim, t), Ok(Take::Allowed));
        }
        assert_eq!(s.take(key(1), lim, t), Ok(Take::Limited { retry_after: 1 }));
        // Another subject has its own bucket.
        assert_eq!(s.take(key(2), lim, t), Ok(Take::Allowed));
        // Half a second refills one token.
        let later = t + Duration::from_millis(500);
        assert_eq!(s.take(key(1), lim, later), Ok(Take::Allowed));
        assert!(matches!(
            s.take(key(1), lim, later),
            Ok(Take::Limited { .. })
        ));
    }

    #[test]
    fn a_full_store_says_so_and_drops_refilled_buckets() {
        let s = MemoryStore::new(SHARDS); // one bucket per shard
        let lim = Limit {
            per_second: 1.0,
            burst: 2,
        };
        let t = Instant::now();
        let mut full = 0;
        for n in 0..64 {
            if s.take(key(n), lim, t) == Err(StoreError::Full) {
                full += 1;
            }
        }
        assert!(full > 0, "some shard filled");
        assert!(s.len() <= SHARDS);
        // Seconds later every bucket has refilled, so space comes back.
        let later = t + Duration::from_secs(5);
        for n in 0..64 {
            let _ = s.take(key(n), lim, later);
        }
        assert!(
            s.take(key(200), lim, later + Duration::from_secs(5))
                .is_ok()
        );
    }
}
