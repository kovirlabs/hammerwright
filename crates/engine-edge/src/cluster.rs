//! Rate-limit counts shared between the doors of one cell (no consensus).
//!
//! Each door counts in its own [`MemoryStore`] and notes every token it
//! lets through. Every `interval_ms` it sends those notes to each peer in
//! UDP datagrams signed with HMAC-SHA256; a peer spends the same tokens
//! from its own buckets ([`MemoryStore::debit`]). So a door's bucket holds
//! its own takes plus the latest takes its peers reported, and a client
//! spreading requests over the doors meets about one global limit.
//!
//! Worst case: a peer's takes arrive up to one interval late, so with `p`
//! peers the doors together let through at most about
//! `limit × (1 + p × interval / window)` in a window, where `window` is the
//! time a bucket takes to refill (`burst / per_second`).
//!
//! A peer not heard from for `peer_timeout_ms` is lost. While one is lost,
//! a rate rule with `fail = "closed"` allows its limit divided by the
//! number of doors; one with `fail = "open"` keeps its limit and counts
//! without the lost peer's takes.
//!
//! A datagram is dropped unless its tag verifies, it names a listed peer,
//! it was built from the same rate rules, it is fresh (sent within
//! `max_age_ms`), and its sequence number is new for the sender's process
//! (a 64-message window per process epoch). Datagrams are not resent: a
//! lost one is a count this door misses.

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::UdpSocket;

use crate::config::{Cluster, Config, Fail, Rule};
use crate::counter::{CounterKey, CounterStore, Limit, MemoryStore, StoreError, Subject, Take};

type HmacSha256 = Hmac<Sha256>;

const MAGIC: &[u8; 4] = b"HWE1";
/// magic, rules fingerprint, sender (ip, port), epoch, seq, sent (unix ms),
/// entry count.
const HEAD: usize = 4 + 8 + 16 + 2 + 8 + 8 + 8 + 2;
/// rule, subject tag, subject (16 bytes), tokens.
const ENTRY: usize = 2 + 1 + 16 + 4;
const TAG: usize = 32;
/// Below the common 1500-byte MTU with IP and UDP headers to spare.
const DATAGRAM: usize = 1400;
const PER_DATAGRAM: usize = (DATAGRAM - HEAD - TAG) / ENTRY;
/// Entries sent per interval at most; beyond it (a flood of new subjects
/// in one interval) the rest are counted here only.
const MAX_ENTRIES: usize = 65_536;

/// The shared key, read from `key_file`: at least 32 bytes after trimming
/// whitespace, and the file readable by its owner only.
pub fn read_key(path: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::os::unix::fs::PermissionsExt;
    let name = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("[cluster] key_file {name}: {e}"))?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!(
            "[cluster] key_file {name} has mode {mode:o}: make it 0600 (owner only)"
        ));
    }
    let raw = std::fs::read(path).map_err(|e| format!("[cluster] key_file {name}: {e}"))?;
    let key = raw.trim_ascii().to_vec();
    if key.len() < 32 {
        return Err(format!(
            "[cluster] key_file {name} holds {} bytes: use at least 32 (openssl rand -hex 32)",
            key.len()
        ));
    }
    Ok(key)
}

/// SipHash keys for `rate_key` header values: random per process, or
/// derived from the shared key so every door files a key under the same
/// bucket.
pub fn hash_keys(shared: Option<&[u8]>) -> (u64, u64) {
    let bytes: [u8; 16] = match shared {
        Some(k) => {
            let mut m = HmacSha256::new_from_slice(k).expect("hmac takes any key length");
            m.update(b"hammerwright-edge rate_key v1");
            m.finalize().into_bytes()[..16]
                .try_into()
                .expect("16 bytes")
        }
        None => {
            let mut b = [0u8; 16];
            use std::io::Read;
            std::fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(&mut b))
                .expect("reading /dev/urandom");
            b
        }
    };
    (
        u64::from_le_bytes(bytes[..8].try_into().expect("8")),
        u64::from_le_bytes(bytes[8..].try_into().expect("8")),
    )
}

/// What the doors must agree on: each rate rule's place, kind, shape and
/// header. Doors whose rules differ drop each other's datagrams.
fn fingerprint(rules: &[Rule]) -> u64 {
    let mut h = Sha256::new();
    for (i, r) in rules.iter().enumerate() {
        if let Some(l) = r.rate() {
            h.update((i as u16).to_le_bytes());
            h.update(r.kind().as_bytes());
            h.update(l.per_second.to_bits().to_le_bytes());
            h.update(l.burst.to_le_bytes());
            if let Rule::RateKey(k) = r {
                h.update(k.header.to_ascii_lowercase().as_bytes());
            }
        }
    }
    u64::from_le_bytes(h.finalize()[..8].try_into().expect("8"))
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Sequence numbers seen from one peer process.
#[derive(Default)]
struct Window {
    epoch: u64,
    top: u64,
    bits: u64,
    /// When this epoch was last accepted (unix ms).
    heard: u64,
}

impl Window {
    /// Accepts `(epoch, seq)` once. A later epoch is a restarted peer. An
    /// earlier epoch is accepted only once the current one has been silent
    /// for `max_age` (a restart with the clock set back): any datagram an
    /// attacker kept from before is stale by then.
    fn accept(&mut self, epoch: u64, seq: u64, now_ms: u64, max_age: u64) -> bool {
        if epoch != self.epoch {
            if epoch < self.epoch && now_ms.saturating_sub(self.heard) <= max_age {
                return false;
            }
            *self = Window {
                epoch,
                top: seq,
                bits: 1,
                heard: now_ms,
            };
            return true;
        }
        if seq > self.top {
            let shift = seq - self.top;
            self.bits = if shift >= 64 { 0 } else { self.bits << shift };
            self.bits |= 1;
            self.top = seq;
        } else {
            let back = self.top - seq;
            if back >= 64 || self.bits & (1 << back) != 0 {
                return false;
            }
            self.bits |= 1 << back;
        }
        self.heard = now_ms;
        true
    }
}

struct Peer {
    addr: SocketAddr,
    /// Last accepted datagram, in ms since the store started, plus one
    /// (0: never heard).
    heard: AtomicU64,
    window: Mutex<Window>,
    datagrams: AtomicU64,
    tokens: AtomicU64,
}

/// Datagrams dropped, by reason.
#[derive(Default)]
struct Drops {
    malformed: AtomicU64,
    bad_tag: AtomicU64,
    unknown_peer: AtomicU64,
    rules_differ: AtomicU64,
    stale: AtomicU64,
    replayed: AtomicU64,
    /// Entries this door could not send (over [`MAX_ENTRIES`] in one
    /// interval).
    unsent: AtomicU64,
}

/// The shared store: a recording [`MemoryStore`] plus the peers' state.
pub struct SharedStore {
    local: MemoryStore,
    /// By rule index: a rate rule's shape and fail mode.
    rules: Vec<Option<(Limit, Fail)>>,
    fingerprint: u64,
    me: SocketAddr,
    peers: Vec<Peer>,
    key: Vec<u8>,
    interval: Duration,
    peer_timeout_ms: u64,
    max_age_ms: u64,
    started: Instant,
    epoch: u64,
    seq: AtomicU64,
    drops: Drops,
}

impl SharedStore {
    pub fn new(cfg: &Config, key: Vec<u8>) -> Result<SharedStore, String> {
        let c: &Cluster = cfg.cluster.as_ref().ok_or("no [cluster] table")?;
        Ok(SharedStore {
            local: MemoryStore::recording(cfg.listen.counters),
            rules: cfg
                .rules
                .iter()
                .map(|r| Some((r.rate()?, r.fail()?)))
                .collect(),
            fingerprint: fingerprint(&cfg.rules),
            me: c.bind,
            peers: c
                .peers
                .iter()
                .map(|&addr| Peer {
                    addr,
                    heard: AtomicU64::new(0),
                    window: Mutex::new(Window::default()),
                    datagrams: AtomicU64::new(0),
                    tokens: AtomicU64::new(0),
                })
                .collect(),
            key,
            interval: Duration::from_millis(c.interval_ms),
            peer_timeout_ms: c.peer_timeout_ms,
            max_age_ms: c.max_age_ms,
            started: Instant::now(),
            epoch: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64),
            seq: AtomicU64::new(0),
            drops: Drops::default(),
        })
    }

    /// The `rate_key` hash keys every door derives from the shared key.
    pub fn hash_keys(&self) -> (u64, u64) {
        hash_keys(Some(&self.key))
    }

    /// The doors of the cell, this one included.
    pub fn doors(&self) -> u32 {
        self.peers.len() as u32 + 1
    }

    fn since_start(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started).as_millis() as u64
    }

    fn is_up(&self, p: &Peer, now: Instant) -> bool {
        let heard = p.heard.load(Relaxed);
        heard != 0 && (self.since_start(now) + 1).saturating_sub(heard) <= self.peer_timeout_ms
    }

    /// Peers not heard from within `peer_timeout_ms` (never heard counts).
    pub fn lost(&self, now: Instant) -> usize {
        self.peers.iter().filter(|p| !self.is_up(p, now)).count()
    }

    /// Sends what this door let through since the last call to every peer
    /// (an empty datagram still says the door is up).
    async fn flush(&self, sock: &UdpSocket) {
        let mut taken = self.local.drain_taken();
        if taken.len() > MAX_ENTRIES {
            self.drops
                .unsent
                .fetch_add((taken.len() - MAX_ENTRIES) as u64, Relaxed);
            taken.truncate(MAX_ENTRIES);
        }
        let mut chunks = taken.chunks(PER_DATAGRAM).peekable();
        if chunks.peek().is_none() {
            let d = self.datagram(&[]);
            for p in &self.peers {
                let _ = sock.send_to(&d, p.addr).await;
            }
        }
        for chunk in chunks {
            let d = self.datagram(chunk);
            for p in &self.peers {
                let _ = sock.send_to(&d, p.addr).await;
            }
        }
    }

    fn datagram(&self, entries: &[(CounterKey, u32)]) -> Vec<u8> {
        let mut d = Vec::with_capacity(HEAD + entries.len() * ENTRY + TAG);
        d.extend_from_slice(MAGIC);
        d.extend_from_slice(&self.fingerprint.to_le_bytes());
        d.extend_from_slice(&v6(self.me.ip()).octets());
        d.extend_from_slice(&self.me.port().to_le_bytes());
        d.extend_from_slice(&self.epoch.to_le_bytes());
        d.extend_from_slice(&self.seq.fetch_add(1, Relaxed).to_le_bytes());
        d.extend_from_slice(&unix_ms().to_le_bytes());
        d.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (k, n) in entries {
            d.extend_from_slice(&k.rule.to_le_bytes());
            let (tag, v): (u8, [u8; 16]) = match k.subject {
                Subject::Net(IpAddr::V4(a)) => (4, a.to_ipv6_mapped().octets()),
                Subject::Net(IpAddr::V6(a)) => (6, a.octets()),
                Subject::Key(h) => {
                    let mut v = [0; 16];
                    v[..8].copy_from_slice(&h.to_le_bytes());
                    (b'K', v)
                }
            };
            d.push(tag);
            d.extend_from_slice(&v);
            d.extend_from_slice(&n.to_le_bytes());
        }
        let mut m = HmacSha256::new_from_slice(&self.key).expect("hmac takes any key length");
        m.update(&d);
        d.extend_from_slice(&m.finalize().into_bytes());
        d
    }

    /// Checks one datagram and spends its tokens. Public for the tests,
    /// which feed it tampered and replayed datagrams.
    pub fn receive(&self, d: &[u8], now: Instant) -> Result<usize, &'static str> {
        let drop = |c: &AtomicU64, why| {
            c.fetch_add(1, Relaxed);
            Err(why)
        };
        if d.len() < HEAD + TAG || &d[..4] != MAGIC {
            return drop(&self.drops.malformed, "malformed");
        }
        let (body, tag) = d.split_at(d.len() - TAG);
        let mut m = HmacSha256::new_from_slice(&self.key).expect("hmac takes any key length");
        m.update(body);
        if m.verify_slice(tag).is_err() {
            return drop(&self.drops.bad_tag, "bad tag");
        }
        let u64_at = |i: usize| u64::from_le_bytes(body[i..i + 8].try_into().expect("8"));
        let ip: [u8; 16] = body[12..28].try_into().expect("16");
        let ip = Ipv6Addr::from(ip);
        let ip = ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4);
        let sender = SocketAddr::new(ip, u16::from_le_bytes([body[28], body[29]]));
        let Some(peer) = self.peers.iter().find(|p| p.addr == sender) else {
            return drop(&self.drops.unknown_peer, "unknown peer");
        };
        if u64_at(4) != self.fingerprint {
            return drop(&self.drops.rules_differ, "rules differ");
        }
        let (epoch, seq, sent) = (u64_at(30), u64_at(38), u64_at(46));
        let count = u16::from_le_bytes([body[54], body[55]]) as usize;
        if body.len() != HEAD + count * ENTRY {
            return drop(&self.drops.malformed, "malformed");
        }
        let now_ms = unix_ms();
        if now_ms.abs_diff(sent) > self.max_age_ms {
            return drop(&self.drops.stale, "stale");
        }
        let fresh = peer
            .window
            .lock()
            .is_ok_and(|mut w| w.accept(epoch, seq, now_ms, self.max_age_ms));
        if !fresh {
            return drop(&self.drops.replayed, "replayed");
        }
        peer.heard.store(self.since_start(now) + 1, Relaxed);
        peer.datagrams.fetch_add(1, Relaxed);
        let mut tokens = 0u64;
        for e in body[HEAD..].as_chunks::<ENTRY>().0 {
            let rule = u16::from_le_bytes([e[0], e[1]]);
            let v: [u8; 16] = e[3..19].try_into().expect("16");
            let subject = match e[2] {
                4 => match Ipv6Addr::from(v).to_ipv4_mapped() {
                    Some(a) => Subject::Net(IpAddr::V4(a)),
                    None => continue,
                },
                6 => Subject::Net(IpAddr::V6(Ipv6Addr::from(v))),
                b'K' => Subject::Key(u64::from_le_bytes(v[..8].try_into().expect("8"))),
                _ => continue,
            };
            let n = u32::from_le_bytes(e[19..23].try_into().expect("4"));
            let Some(Some((limit, _))) = self.rules.get(rule as usize) else {
                continue;
            };
            self.local
                .debit(CounterKey { rule, subject }, n, *limit, now);
            tokens += u64::from(n);
        }
        peer.tokens.fetch_add(tokens, Relaxed);
        Ok(count)
    }

    /// Sends this door's takes every interval and spends the peers' as
    /// they arrive, until the future is dropped.
    pub async fn run(&self, sock: UdpSocket) {
        let mut tick = tokio::time::interval(self.interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut buf = vec![0u8; DATAGRAM + 100];
        loop {
            tokio::select! {
                _ = tick.tick() => self.flush(&sock).await,
                got = sock.recv_from(&mut buf) => {
                    if let Ok((n, _)) = got {
                        let _ = self.receive(&buf[..n], Instant::now());
                    }
                }
            }
        }
    }

    /// The `cluster` part of `/_edge/status`.
    fn status(&self, now: Instant) -> Value {
        let at = self.since_start(now);
        json!({
            "bind": self.me.to_string(),
            "doors": self.doors(),
            "interval_ms": self.interval.as_millis() as u64,
            "peers": self.peers.iter().map(|p| {
                let heard = p.heard.load(Relaxed);
                json!({
                    "addr": p.addr.to_string(),
                    "up": self.is_up(p, now),
                    "heard_ms_ago": (heard != 0).then(|| (at + 1).saturating_sub(heard)),
                    "datagrams": p.datagrams.load(Relaxed),
                    "tokens": p.tokens.load(Relaxed),
                })
            }).collect::<Vec<_>>(),
            "dropped": {
                "malformed": self.drops.malformed.load(Relaxed),
                "bad_tag": self.drops.bad_tag.load(Relaxed),
                "unknown_peer": self.drops.unknown_peer.load(Relaxed),
                "rules_differ": self.drops.rules_differ.load(Relaxed),
                "stale": self.drops.stale.load(Relaxed),
                "replayed": self.drops.replayed.load(Relaxed),
                "unsent_entries": self.drops.unsent.load(Relaxed),
            },
        })
    }
}

impl CounterStore for SharedStore {
    fn take(&self, key: CounterKey, limit: Limit, now: Instant) -> Result<Take, StoreError> {
        let closed = matches!(
            self.rules.get(key.rule as usize),
            Some(Some((_, Fail::Closed)))
        );
        let limit = if closed && self.lost(now) > 0 {
            divided(limit, self.doors())
        } else {
            limit
        };
        self.local.take(key, limit, now)
    }
}

/// A closed rule's share while a peer is lost.
fn divided(l: Limit, doors: u32) -> Limit {
    Limit {
        per_second: l.per_second / f64::from(doors),
        burst: (l.burst / doors).max(1),
    }
}

fn v6(ip: IpAddr) -> Ipv6Addr {
    match ip {
        IpAddr::V4(a) => a.to_ipv6_mapped(),
        IpAddr::V6(a) => a,
    }
}

/// `/_edge/status`: each engine node's state, each rate rule's mode now,
/// and the peers.
pub fn status(nodes: Value, rules: &[Rule], shared: Option<&SharedStore>, now: Instant) -> Value {
    let lost = shared.map_or(0, |s| s.lost(now));
    let doors = shared.map_or(1, |s| s.doors());
    let rules: Vec<Value> = rules
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let l = r.rate()?;
            let fail = r.fail()?;
            let (mode, eff) = match (shared, lost, fail) {
                (None, ..) => ("local", l),
                (Some(_), 0, _) => ("shared", l),
                (Some(_), _, Fail::Open) => ("open", l),
                (Some(_), _, Fail::Closed) => ("divided", divided(l, doors)),
            };
            Some(json!({
                "rule": i + 1,
                "kind": r.kind(),
                "fail": if fail == Fail::Open { "open" } else { "closed" },
                "mode": mode,
                "per_second": eff.per_second,
                "burst": eff.burst,
            }))
        })
        .collect();
    json!({
        "nodes": nodes,
        "doors": doors,
        "lost_peers": lost,
        "rules": rules,
        "cluster": shared.map(|s| s.status(now)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[u8] = b"0123456789abcdef0123456789abcdef";

    fn door(bind: &str, peers: &[&str], burst: u32) -> SharedStore {
        let peers = peers
            .iter()
            .map(|p| format!("{p:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        let cfg = Config::parse(&format!(
            r#"
            [listen]
            addr = "127.0.0.1:0"
            [upstream]
            nodes = ["127.0.0.1:1"]
            [cluster]
            bind = "{bind}"
            peers = [{peers}]
            key_file = "unused"
            [[rule]]
            kind = "rate_ip"
            fail = "open"
            per_second = 1
            burst = {burst}
            "#
        ))
        .unwrap();
        SharedStore::new(&cfg, KEY.to_vec()).unwrap()
    }

    fn key() -> CounterKey {
        CounterKey {
            rule: 0,
            subject: Subject::Net(IpAddr::from([192, 0, 2, 7])),
        }
    }

    const LIM: Limit = Limit {
        per_second: 1.0,
        burst: 5,
    };

    /// Re-signs a datagram after its body was changed (as a key holder).
    fn resign(d: &mut Vec<u8>) {
        d.truncate(d.len() - TAG);
        let mut m = HmacSha256::new_from_slice(KEY).unwrap();
        m.update(d);
        d.extend_from_slice(&m.finalize().into_bytes());
    }

    #[test]
    fn a_peers_takes_are_spent_here_once() {
        let a = door("127.0.0.1:7001", &["127.0.0.1:7002"], 5);
        let b = door("127.0.0.1:7002", &["127.0.0.1:7001"], 5);
        let t = Instant::now();
        for _ in 0..3 {
            assert_eq!(a.take(key(), LIM, t), Ok(Take::Allowed));
        }
        let taken = a.local.drain_taken();
        assert_eq!(taken, vec![(key(), 3)]);
        let d = a.datagram(&taken);
        assert_eq!(b.receive(&d, t), Ok(1));
        // b has 5 - 3 left.
        assert_eq!(b.take(key(), LIM, t), Ok(Take::Allowed));
        assert_eq!(b.take(key(), LIM, t), Ok(Take::Allowed));
        assert!(matches!(b.take(key(), LIM, t), Ok(Take::Limited { .. })));
        // The same datagram again: dropped, nothing spent twice.
        assert_eq!(b.receive(&d, t), Err("replayed"));
        assert_eq!(b.drops.replayed.load(Relaxed), 1);
        assert_eq!(b.lost(t), 0);
    }

    /// The documented bound on a flood: a burst at every door inside one
    /// sync round passes once per door, and the doors then pay it back.
    #[test]
    fn a_burst_at_both_doors_in_one_round_is_paid_back() {
        let mut a = door("127.0.0.1:7001", &["127.0.0.1:7002"], LIM.burst);
        let mut b = door("127.0.0.1:7002", &["127.0.0.1:7001"], LIM.burst);
        // Freshness goes by the wall clock; a stalled run must not matter.
        a.max_age_ms = u64::MAX;
        b.max_age_ms = u64::MAX;
        let t = Instant::now();
        let at = |s: u64| t + Duration::from_secs(s);
        // Ten bursts' worth of requests at one door; how many pass.
        let flood = |d: &SharedStore, now| {
            (0..10 * LIM.burst)
                .filter(|_| d.take(key(), LIM, now) == Ok(Take::Allowed))
                .count() as u32
        };
        // Both doors' notes are taken before either is delivered, as when
        // they cross on the wire.
        let exchange = |now| {
            let from_a = a.datagram(&a.local.drain_taken());
            let from_b = b.datagram(&b.local.drain_taken());
            a.receive(&from_b, now).unwrap();
            b.receive(&from_a, now).unwrap();
        };

        let mut passed = flood(&a, t) + flood(&b, t);
        assert_eq!(passed, 2 * LIM.burst, "one burst per door, no more");
        exchange(t);

        // Both buckets are now a whole burst below zero. At one token per
        // second nothing passes at either door until that is paid back.
        let debt = u64::from(LIM.burst);
        for s in 0..=debt {
            assert_eq!(flood(&a, at(s)) + flood(&b, at(s)), 0, "after {s} s");
            exchange(at(s));
        }
        // The next token is one for both doors together.
        passed += flood(&a, at(debt + 1));
        exchange(at(debt + 1));
        passed += flood(&b, at(debt + 1));
        // In all, what a single door would have let through by now.
        assert_eq!(passed, LIM.burst + debt as u32 + 1);
    }

    #[test]
    fn tampered_stale_and_foreign_datagrams_are_dropped() {
        let a = door("127.0.0.1:7001", &["127.0.0.1:7002"], 5);
        let b = door("127.0.0.1:7002", &["127.0.0.1:7001"], 5);
        let t = Instant::now();
        let entries = [(key(), 4)];

        // One bit flipped in the tokens: the tag no longer verifies.
        let mut d = a.datagram(&entries);
        let at = HEAD + ENTRY - 1;
        d[at] ^= 1;
        assert_eq!(b.receive(&d, t), Err("bad tag"));
        // A tag made with another key.
        let mut d = a.datagram(&entries);
        let n = d.len();
        d[n - 1] ^= 0x80;
        assert_eq!(b.receive(&d, t), Err("bad tag"));
        // Cut short, or not ours.
        assert_eq!(b.receive(&d[..20], t), Err("malformed"));
        assert_eq!(b.receive(b"GET / HTTP/1.1\r\n\r\n0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890", t), Err("malformed"));

        // Sent long ago (by a key holder replaying an old message).
        let mut d = a.datagram(&entries);
        d[46..54].copy_from_slice(&(unix_ms() - 60_000).to_le_bytes());
        resign(&mut d);
        assert_eq!(b.receive(&d, t), Err("stale"));

        // From a door b does not list, or with other rate rules.
        let c = door("127.0.0.1:7003", &["127.0.0.1:7002"], 5);
        assert_eq!(b.receive(&c.datagram(&entries), t), Err("unknown peer"));
        let other = door("127.0.0.1:7001", &["127.0.0.1:7002"], 9);
        assert_eq!(b.receive(&other.datagram(&entries), t), Err("rules differ"));
        // b's own datagram sent back to it.
        assert_eq!(b.receive(&b.datagram(&entries), t), Err("unknown peer"));

        // None of it spent a token: b still has its full burst.
        for _ in 0..5 {
            assert_eq!(b.take(key(), LIM, t), Ok(Take::Allowed));
        }
        assert_eq!(b.drops.bad_tag.load(Relaxed), 2);
        assert_eq!(b.drops.stale.load(Relaxed), 1);
        assert_eq!(b.lost(t), 1, "nothing accepted, so a is still unheard");
    }

    #[test]
    fn the_window_takes_each_sequence_once() {
        let mut w = Window::default();
        let t = 1_000_000;
        assert!(w.accept(5, 10, t, 5000));
        assert!(!w.accept(5, 10, t, 5000));
        assert!(w.accept(5, 12, t, 5000));
        // Out of order but inside the window: once.
        assert!(w.accept(5, 11, t, 5000));
        assert!(!w.accept(5, 11, t, 5000));
        // Too far back.
        assert!(w.accept(5, 200, t, 5000));
        assert!(!w.accept(5, 100, t, 5000));
        // A restarted peer starts a later epoch.
        assert!(w.accept(6, 0, t, 5000));
        // The old process's datagrams are refused while the new one is heard...
        assert!(!w.accept(5, 201, t + 10, 5000));
        // ...and an earlier epoch is taken once the current one is long silent.
        assert!(w.accept(4, 0, t + 6000, 5000));
    }

    #[test]
    fn a_closed_rule_divides_at_least_one_token() {
        let l = divided(
            Limit {
                per_second: 9.0,
                burst: 2,
            },
            3,
        );
        assert_eq!(l.burst, 1);
        assert_eq!(l.per_second, 3.0);
    }
}
