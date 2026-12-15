//! The control room's gate on the public listener (DECISIONS.md, "The
//! control room (2026-11-30)"): the levers that act on every request.
//!
//! * **Modes:** normal, read-only (requests that change something are
//!   refused) and published-files-only (only published files are served;
//!   no feature, no render on a miss, no request page).
//! * **Blocks:** addresses and networks that get `403` for everything.
//! * **A per-address rate limit** (a token bucket per address).
//! * **The "under attack" check:** every visitor must hold a pass cookie
//!   (an HMAC of their address and an expiry). A plain HTML interstitial
//!   sets it and continues after a second, or by a link: no script, so it
//!   works with assistive technology and without JavaScript. Clients that
//!   keep no cookies (most floods) never get past it.
//!
//! The control room's own pages (`/admin/control/`), the engine UI's
//! assets and the health endpoint are exempt from the modes, the rate
//! limit and the check, so operators can always reach their levers; blocks
//! apply to them too on this listener (the separate control listener has
//! its own allow-list).
//!
//! **Cost when every lever is at rest:** one relaxed atomic load and the
//! request counters (two clock reads, three relaxed adds) per request, so
//! the published-file path is unchanged within measurement
//! (`scripts/check-speed.sh`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

/// Paths the modes, the rate limit and the check never refuse.
pub const EXEMPT: [&str; 3] = ["/admin/control/", "/_engine/ui/", "/_engine/health"];

/// The most blocked networks at once.
pub const MAX_BLOCKS: usize = 4096;

const READ_ONLY: u32 = 1;
const FILES_ONLY: u32 = 2;
const BLOCKS: u32 = 4;
const CHALLENGE: u32 = 8;
const RATE: u32 = 16;

/// How long a pass from the "under attack" check lasts.
pub const PASS_SECONDS: u64 = 3600;

/// What the site answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    Normal,
    /// Reads only: requests that would change something are refused.
    ReadOnly,
    /// Published files only (plus the control room and health).
    FilesOnly,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Normal => "normal",
            Mode::ReadOnly => "read-only",
            Mode::FilesOnly => "files-only",
        }
    }

    pub fn from_name(s: &str) -> Option<Mode> {
        match s {
            "normal" => Some(Mode::Normal),
            "read-only" | "readonly" => Some(Mode::ReadOnly),
            "files-only" | "published-files-only" => Some(Mode::FilesOnly),
            _ => None,
        }
    }
}

/// An address or a network (`203.0.113.7`, `203.0.113.0/24`,
/// `2001:db8::/32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    pub fn parse(s: &str) -> Result<Net, String> {
        let s = s.trim();
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = a
            .parse()
            .map_err(|_| format!("`{s}` is not an address or a network (203.0.113.0/24)"))?;
        let addr = canonical(addr);
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("`{s}`: the prefix length must be 0 to {max}"))?,
            None => max,
        };
        Ok(Net {
            addr: mask(addr, prefix),
            prefix,
        })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = canonical(ip);
        ip.is_ipv4() == self.addr.is_ipv4() && mask(ip, self.prefix) == self.addr
    }

    /// How many addresses it holds (saturating), for previews.
    pub fn size(&self) -> u128 {
        let bits = if self.addr.is_ipv4() { 32 } else { 128 } - u32::from(self.prefix);
        1u128.checked_shl(bits).unwrap_or(u128::MAX)
    }
}

impl std::fmt::Display for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

impl Serialize for Net {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Net {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Net, D::Error> {
        let s = String::deserialize(d)?;
        Net::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// IPv4-mapped IPv6 addresses (a dual-stack socket's peers) as IPv4.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

fn mask(ip: IpAddr, prefix: u8) -> IpAddr {
    match ip {
        IpAddr::V4(a) => {
            let m = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - u32::from(prefix))
            };
            IpAddr::V4((u32::from(a) & m).into())
        }
        IpAddr::V6(a) => {
            let m = if prefix == 0 {
                0
            } else {
                u128::MAX << (128 - u32::from(prefix))
            };
            IpAddr::V6((u128::from(a) & m).into())
        }
    }
}

/// Request counters for the control room's graphs (totals since the
/// start; the sampler takes differences).
#[derive(Debug, Default)]
pub struct Stats {
    requests: AtomicU64,
    errors: AtomicU64,
    latency_us: AtomicU64,
    latency_max_us: AtomicU64,
    blocked: AtomicU64,
    challenged: AtomicU64,
    limited: AtomicU64,
    refused: AtomicU64,
}

/// The counters at one moment.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Counts {
    pub requests: u64,
    /// Answers `500` and above, other than `503`.
    pub errors: u64,
    /// The sum of every answer's time to its first byte, in microseconds.
    pub latency_us: u64,
    /// The slowest answer since the last [`Stats::take_max`].
    pub latency_max_us: u64,
    pub blocked: u64,
    pub challenged: u64,
    pub limited: u64,
    /// Refused by a mode (read-only, files-only).
    pub refused: u64,
}

impl Stats {
    fn record(&self, start: Instant, status: StatusCode) {
        let us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.latency_us.fetch_add(us, Ordering::Relaxed);
        self.latency_max_us.fetch_max(us, Ordering::Relaxed);
        if status.is_server_error() && status != StatusCode::SERVICE_UNAVAILABLE {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The counters now, without resetting anything.
    pub fn peek(&self) -> Counts {
        Counts {
            requests: self.requests.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
            latency_us: self.latency_us.load(Ordering::Relaxed),
            latency_max_us: self.latency_max_us.load(Ordering::Relaxed),
            blocked: self.blocked.load(Ordering::Relaxed),
            challenged: self.challenged.load(Ordering::Relaxed),
            limited: self.limited.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
        }
    }

    /// The counters now (the slowest answer is reset to zero: one reader,
    /// the control room's sampler).
    pub fn take(&self) -> Counts {
        Counts {
            requests: self.requests.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
            latency_us: self.latency_us.load(Ordering::Relaxed),
            latency_max_us: self.latency_max_us.swap(0, Ordering::Relaxed),
            blocked: self.blocked.load(Ordering::Relaxed),
            challenged: self.challenged.load(Ordering::Relaxed),
            limited: self.limited.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
        }
    }
}

/// Where an address is needed for a client [`Trust::client`] could not
/// name (behind a trusted proxy): the unspecified address, one shared
/// bucket for every such client.
pub const UNKNOWN_CLIENT: IpAddr = IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);

/// A request whose client [`Trust::client`] could not name, marked by the
/// defense layer so the [`crate::web::Client`] extractor does not fall back
/// to the peer (the proxy).
#[derive(Debug, Clone, Copy)]
pub struct ClientUnknown;

/// The client's address as the front door's trust rule resolved it
/// ([`Trust::client`]), put in the request's extensions by
/// the defense layer, with its rate-limit key (`net`: IPv6 masked to the
/// configured prefix). Without the layer the peer is the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientAddr {
    pub ip: IpAddr,
    pub net: IpAddr,
}

/// Who the client is behind a proxy, for every use of the client's
/// address (blocks, the rate limit, the "under attack" pass, the audit
/// log, the control listener's allow-list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trust {
    /// Peers whose `X-Forwarded-For` is believed (the front door: Caddy
    /// on this host is `127.0.0.0/8` and `::1`). Empty: never.
    pub proxies: Vec<Net>,
    /// How many trusted proxies append to `X-Forwarded-For`: the client is
    /// the entry this many places from the right (1: the one the front
    /// door added).
    pub hops: usize,
    /// IPv6 clients are counted by this prefix for the rate limit (one
    /// subscriber usually holds a whole /64).
    pub ipv6_prefix: u8,
}

impl Default for Trust {
    fn default() -> Self {
        Trust {
            proxies: Vec::new(),
            hops: 1,
            ipv6_prefix: 64,
        }
    }
}

impl Trust {
    /// The client's address. From a peer that is not a trusted proxy: the
    /// peer. From a trusted proxy: the entry `hops` places from the right of
    /// every `X-Forwarded-For` line joined in order, or `None` (unknown)
    /// when those rightmost `hops` entries are missing, too few, or not all
    /// addresses. The proxy's own address is never taken for the client.
    /// No peer (no connection info): `None`.
    ///
    /// Only the rightmost `hops` entries are read, as raw bytes: whatever
    /// the client wrote to their left (any bytes, any number of lines) is
    /// neither decoded nor parsed, so it can neither be taken nor make the
    /// client unknown. The edge repeats this rule
    /// (`engine_edge::net::Trust::client`); both run the cases in
    /// `tests/forwarded_for.cases`.
    pub fn client(&self, headers: &HeaderMap, peer: Option<IpAddr>) -> Option<IpAddr> {
        let peer = peer.map(canonical)?;
        if !self.is_proxy(peer) {
            return Some(peer);
        }
        let mut left = self.hops;
        for line in headers.get_all("x-forwarded-for").iter().rev() {
            for entry in line.as_bytes().rsplit(|&b| b == b',') {
                let ip = std::str::from_utf8(entry.trim_ascii())
                    .ok()?
                    .parse::<IpAddr>()
                    .ok()?;
                left -= 1;
                if left == 0 {
                    return Some(canonical(ip));
                }
            }
        }
        None
    }

    /// Whether `peer` is one of the trusted proxies.
    pub fn is_proxy(&self, peer: IpAddr) -> bool {
        self.hops > 0 && self.proxies.iter().any(|n| n.contains(canonical(peer)))
    }

    /// The rate limit's key for `ip`: IPv6 masked to `ipv6_prefix`.
    pub fn key(&self, ip: IpAddr) -> IpAddr {
        match canonical(ip) {
            IpAddr::V6(_) => mask(ip, self.ipv6_prefix.min(128)),
            v4 => v4,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    at: Instant,
}

const SHARDS: usize = 16;
/// Addresses remembered per shard of the rate limit before the shard is
/// cleared (memory stays bounded under a flood of many addresses).
const SHARD_CAP: usize = 4096;
/// Entries looked at to pick one to forget when a shard is full.
const EVICT_SAMPLE: usize = 16;

/// The levers that act on every public request. Cheap to share
/// (`Arc<Gate>`); every setter takes effect on the next request.
pub struct Gate {
    flags: AtomicU32,
    mode: AtomicU32,
    blocks: RwLock<Arc<Vec<Net>>>,
    rate: AtomicU32,
    buckets: [Mutex<HashMap<IpAddr, Bucket>>; SHARDS],
    key: RwLock<[u8; 32]>,
    secure_cookie: bool,
    trust: Trust,
    files: OnceLock<Router>,
    pub stats: Stats,
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gate")
            .field("mode", &self.mode())
            .field("rate", &self.rate())
            .finish_non_exhaustive()
    }
}

/// What the gate decided for one request.
enum Verdict {
    Pass,
    Files,
    Answer(Response),
}

impl Gate {
    /// `key` signs the "under attack" passes; `secure_cookie` marks them
    /// `Secure`; `trust` says who the client is behind a proxy.
    pub fn new(key: [u8; 32], secure_cookie: bool, trust: Trust) -> Arc<Gate> {
        Arc::new(Gate {
            flags: AtomicU32::new(0),
            mode: AtomicU32::new(0),
            blocks: RwLock::new(Arc::new(Vec::new())),
            rate: AtomicU32::new(0),
            buckets: std::array::from_fn(|_| Mutex::new(HashMap::new())),
            key: RwLock::new(key),
            secure_cookie,
            trust,
            files: OnceLock::new(),
            stats: Stats::default(),
        })
    }

    fn set_flag(&self, flag: u32, on: bool) {
        if on {
            self.flags.fetch_or(flag, Ordering::Relaxed);
        } else {
            self.flags.fetch_and(!flag, Ordering::Relaxed);
        }
    }

    /// The router of published files alone (no feature, no render on a
    /// miss, no request page): set once by [`crate::serve::router`].
    pub(crate) fn set_files(&self, r: Router) {
        let _ = self.files.set(r);
    }

    pub fn mode(&self) -> Mode {
        match self.mode.load(Ordering::Relaxed) {
            1 => Mode::ReadOnly,
            2 => Mode::FilesOnly,
            _ => Mode::Normal,
        }
    }

    pub fn set_mode(&self, m: Mode) {
        self.mode.store(
            match m {
                Mode::Normal => 0,
                Mode::ReadOnly => 1,
                Mode::FilesOnly => 2,
            },
            Ordering::Relaxed,
        );
        self.set_flag(READ_ONLY, m == Mode::ReadOnly);
        self.set_flag(FILES_ONLY, m == Mode::FilesOnly);
    }

    pub fn blocks(&self) -> Vec<Net> {
        self.blocks
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .to_vec()
    }

    /// Replace the blocked networks.
    pub fn set_blocks(&self, nets: Vec<Net>) {
        let on = !nets.is_empty();
        *self.blocks.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(nets);
        self.set_flag(BLOCKS, on);
    }

    /// Whether `ip` is blocked.
    pub fn is_blocked(&self, ip: IpAddr) -> bool {
        self.blocks
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|n| n.contains(ip))
    }

    /// Requests a second per address (0: no limit).
    pub fn rate(&self) -> u32 {
        self.rate.load(Ordering::Relaxed)
    }

    pub fn set_rate(&self, per_second: u32) {
        self.rate.store(per_second, Ordering::Relaxed);
        for b in &self.buckets {
            b.lock().unwrap_or_else(|p| p.into_inner()).clear();
        }
        self.set_flag(RATE, per_second > 0);
    }

    pub fn challenge(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & CHALLENGE != 0
    }

    pub fn set_challenge(&self, on: bool) {
        self.set_flag(CHALLENGE, on);
    }

    /// A new key for the passes (every visitor is checked again).
    pub fn set_key(&self, key: [u8; 32]) {
        *self.key.write().unwrap_or_else(|p| p.into_inner()) = key;
    }

    /// The client's address of a request (the peer, or behind a trusted
    /// proxy the entry it forwarded; `None`: unknown, see [`Trust::client`]).
    pub fn client(&self, req: &Request) -> Option<IpAddr> {
        let peer = req
            .extensions()
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip());
        self.trust.client(req.headers(), peer)
    }

    /// Who the client is behind a proxy (the control room uses the same
    /// rule for its audit log and its listener's allow-list).
    pub fn trust(&self) -> &Trust {
        &self.trust
    }

    fn pass_mac(&self, ip: IpAddr, expires: u64) -> [u8; 16] {
        let key = *self.key.read().unwrap_or_else(|p| p.into_inner());
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&key).expect("any key length");
        m.update(canonical(ip).to_string().as_bytes());
        m.update(b"|");
        m.update(&expires.to_be_bytes());
        let full = m.finalize().into_bytes();
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }

    /// The pass cookie's value for `ip`, valid until `expires` (seconds
    /// since 1970).
    pub fn pass_for(&self, ip: IpAddr, expires: u64) -> String {
        format!("{expires:x}.{}", hex(&self.pass_mac(ip, expires)))
    }

    fn pass_ok(&self, ip: IpAddr, value: &str) -> bool {
        let Some((exp, mac)) = value.split_once('.') else {
            return false;
        };
        let Ok(exp) = u64::from_str_radix(exp, 16) else {
            return false;
        };
        if exp < now_unix() || exp > now_unix() + PASS_SECONDS + 60 {
            return false;
        }
        let want = hex(&self.pass_mac(ip, exp));
        // Constant time over equal lengths.
        mac.len() == want.len()
            && mac
                .bytes()
                .zip(want.bytes())
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0
    }

    /// The pass cookie's name.
    pub fn pass_cookie(&self) -> &'static str {
        if self.secure_cookie {
            "__Host-hammerwright_pass"
        } else {
            "hammerwright_pass"
        }
    }

    fn allow_rate(&self, ip: IpAddr) -> bool {
        let rate = f64::from(self.rate());
        if rate <= 0.0 {
            return true;
        }
        let ip = self.trust.key(ip);
        let burst = (rate * 2.0).max(1.0);
        let shard = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            ip.hash(&mut h);
            h.finish() as usize % SHARDS
        };
        let mut m = self.buckets[shard]
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        // A new address in a full shard: the least recently seen of a
        // sample is forgotten (an approximate LRU: a flooder, seen
        // constantly, is the last to go), and the newcomer starts with an
        // empty bucket, never a full one. Spraying addresses can therefore
        // neither wipe the buckets nor hand anyone a fresh burst.
        let mut tokens = burst;
        if m.len() >= SHARD_CAP && !m.contains_key(&ip) {
            if let Some(old) = m
                .iter()
                .take(EVICT_SAMPLE)
                .min_by_key(|(_, b)| b.at)
                .map(|(k, _)| *k)
            {
                m.remove(&old);
            }
            tokens = 0.0;
        }
        let b = m.entry(ip).or_insert(Bucket { tokens, at: now });
        b.tokens = (b.tokens + now.duration_since(b.at).as_secs_f64() * rate).min(burst);
        b.at = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn check(&self, flags: u32, req: &Request) -> Verdict {
        // A connection whose client is unknown (behind a trusted proxy that
        // forwarded no usable address) is checked as `UNKNOWN_CLIENT`: all
        // such requests share one rate bucket and one pass, and are never
        // counted as the proxy. Without connection info nothing is checked.
        let ip = self.client(req).or_else(|| {
            req.extensions()
                .get::<axum::extract::ConnectInfo<SocketAddr>>()
                .map(|_| UNKNOWN_CLIENT)
        });
        if flags & BLOCKS != 0
            && let Some(ip) = ip
            && self.is_blocked(ip)
        {
            self.stats.blocked.fetch_add(1, Ordering::Relaxed);
            return Verdict::Answer(plain(
                StatusCode::FORBIDDEN,
                None,
                "Access from your address is blocked.\n",
            ));
        }
        let path = req.uri().path();
        if EXEMPT.iter().any(|p| path.starts_with(p)) || path == "/admin/control" {
            return Verdict::Pass;
        }
        if flags & RATE != 0
            && let Some(ip) = ip
            && !self.allow_rate(ip)
        {
            self.stats.limited.fetch_add(1, Ordering::Relaxed);
            return Verdict::Answer(plain(
                StatusCode::TOO_MANY_REQUESTS,
                Some("1"),
                "Too many requests from your address. Please slow down.\n",
            ));
        }
        if flags & CHALLENGE != 0 {
            let ip = ip.unwrap_or(UNKNOWN_CLIENT);
            let ok =
                cookie(req.headers(), self.pass_cookie()).is_some_and(|v| self.pass_ok(ip, &v));
            if !ok {
                self.stats.challenged.fetch_add(1, Ordering::Relaxed);
                return Verdict::Answer(self.interstitial(ip, req));
            }
        }
        let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
        if flags & (READ_ONLY | FILES_ONLY) != 0 && !safe {
            self.stats.refused.fetch_add(1, Ordering::Relaxed);
            return Verdict::Answer(plain(
                StatusCode::SERVICE_UNAVAILABLE,
                Some("60"),
                "This site is not taking changes for a while (an operator put it in read-only \
                 mode). Nothing was changed. Please try again later.\n",
            ));
        }
        if flags & FILES_ONLY != 0 {
            return Verdict::Files;
        }
        Verdict::Pass
    }

    /// The "under attack" page: sets the pass and continues after a second
    /// (no script); a link continues too.
    fn interstitial(&self, ip: IpAddr, req: &Request) -> Response {
        let expires = now_unix() + PASS_SECONDS;
        let pass = self.pass_for(ip, expires);
        let target = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str())
            .filter(|p| p.starts_with('/') && !p.starts_with("//"))
            .unwrap_or("/");
        let target = {
            let mut out = String::new();
            let _ = crate::templates::escape_html(target, &mut out);
            out
        };
        let body = format!(
            "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<meta name=\"robots\" content=\"noindex\">\n\
<meta http-equiv=\"refresh\" content=\"1;url={target}\">\n<title>Checking your connection</title>\n\
<style>{CSS}</style>\n</head>\n<body>\n<main>\n<h1>Checking your connection</h1>\n\
<p>This site is taking extra care while it is very busy. Your browser is let through in a moment.</p>\n\
<p><a href=\"{target}\">Continue to the page</a></p>\n\
<p><small>Your browser must accept cookies for this site.</small></p>\n</main>\n</body>\n</html>\n"
        );
        let mut r = (StatusCode::SERVICE_UNAVAILABLE, body).into_response();
        let h = r.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        h.insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        let mut c = format!(
            "{}={pass}; Path=/; HttpOnly; SameSite=Lax; Max-Age={PASS_SECONDS}",
            self.pass_cookie()
        );
        if self.secure_cookie {
            c.push_str("; Secure");
        }
        if let Ok(v) = HeaderValue::from_str(&c) {
            h.insert(header::SET_COOKIE, v);
        }
        r
    }
}

const CSS: &str = ":root{color-scheme:light dark}body{margin:0;padding:12vh 1rem;\
font:1.0625rem/1.6 system-ui,sans-serif}main{max-width:34rem;margin:0 auto}";

fn plain(status: StatusCode, retry: Option<&'static str>, body: &'static str) -> Response {
    let mut r = (status, body).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(s) = retry {
        h.insert(header::RETRY_AFTER, HeaderValue::from_static(s));
    }
    r
}

/// A cookie's value from the request's `Cookie` headers.
pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().to_string())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The gate as a layer: [`crate::serve::router`] adds it when
/// [`crate::serve::ServeConfig::gate`] is set.
pub(crate) async fn layer(State(g): State<Arc<Gate>>, req: Request, next: Next) -> Response {
    let start = Instant::now();
    let flags = g.flags.load(Ordering::Relaxed);
    let resp = if flags == 0 {
        next.run(req).await
    } else {
        match g.check(flags, &req) {
            Verdict::Pass => next.run(req).await,
            Verdict::Answer(r) => r,
            Verdict::Files => match g.files.get() {
                Some(files) => {
                    use tower::ServiceExt as _;
                    match files.clone().oneshot(req).await {
                        Ok(r) => r,
                        Err(never) => match never {},
                    }
                }
                None => next.run(req).await,
            },
        }
    };
    g.stats.record(start, resp.status());
    resp
}

/// Free and total bytes of the file system holding `path`.
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: `c` is a valid NUL-terminated path and `st` is a
        // zeroed out-parameter of the right type, written by statvfs.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
        if rc != 0 {
            return None;
        }
        let unit = st.f_frsize as u64;
        Some((st.f_bavail as u64 * unit, st.f_blocks as u64 * unit))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// This process's resident memory, in bytes (Linux).
pub fn resident_memory() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
    #[cfg(unix)]
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    #[cfg(not(unix))]
    let page = 4096;
    Some(pages * page.max(1) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks_parse_and_match() {
        let n = Net::parse("203.0.113.9/24").unwrap();
        assert_eq!(n.to_string(), "203.0.113.0/24");
        assert!(n.contains("203.0.113.200".parse().unwrap()));
        assert!(!n.contains("203.0.114.1".parse().unwrap()));
        // A dual-stack peer.
        assert!(n.contains("::ffff:203.0.113.5".parse().unwrap()));
        let one = Net::parse("198.51.100.7").unwrap();
        assert_eq!(one.to_string(), "198.51.100.7/32");
        assert_eq!(one.size(), 1);
        let v6 = Net::parse("2001:db8::/32").unwrap();
        assert!(v6.contains("2001:db8:1::1".parse().unwrap()));
        assert!(!v6.contains("203.0.113.1".parse().unwrap()));
        assert!(Net::parse("203.0.113.0/33").is_err());
        assert!(Net::parse("example.org").is_err());
    }

    #[test]
    fn passes_are_bound_to_the_address_and_expire() {
        let g = Gate::new([7; 32], false, Trust::default());
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        let other: IpAddr = "192.0.2.2".parse().unwrap();
        let p = g.pass_for(ip, now_unix() + 60);
        assert!(g.pass_ok(ip, &p));
        assert!(!g.pass_ok(other, &p));
        assert!(!g.pass_ok(ip, &g.pass_for(ip, now_unix() - 1)));
        assert!(!g.pass_ok(ip, "zz.00"));
        g.set_key([8; 32]);
        assert!(!g.pass_ok(ip, &p), "a new key checks everyone again");
    }

    #[test]
    fn the_rate_limit_is_a_bucket_per_address() {
        let g = Gate::new([0; 32], false, Trust::default());
        g.set_rate(2);
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        // A burst of twice the rate, then refused.
        assert!(g.allow_rate(a) && g.allow_rate(a) && g.allow_rate(a) && g.allow_rate(a));
        assert!(!g.allow_rate(a));
        assert!(g.allow_rate(b), "another address has its own bucket");
        g.set_rate(0);
        assert!(g.allow_rate(a));
    }

    #[test]
    fn spraying_addresses_does_not_reset_a_flooders_limit() {
        let g = Gate::new([0; 32], false, Trust::default());
        g.set_rate(1);
        let flooder: IpAddr = "198.51.100.9".parse().unwrap();
        while g.allow_rate(flooder) {}
        assert!(!g.allow_rate(flooder));
        // Far more addresses than the shards hold, each asking once, with
        // the flooder asking all along. Its bucket refills one token a
        // second (on a slow machine the loop takes longer than that): a
        // token after a second is the refill, one sooner would be a reset.
        // The drained bucket keeps what refilled since the check before the
        // one that found a token, so the next token is at least a second
        // after that earlier check, not after the drain (under load the
        // gap between checks is long enough to matter).
        let mut drained = std::time::Instant::now();
        let mut last_check = drained;
        let mut flooder_limited = |i: u32| {
            let before = std::mem::replace(&mut last_check, std::time::Instant::now());
            if g.allow_rate(flooder) {
                assert!(
                    drained.elapsed() >= std::time::Duration::from_millis(900),
                    "reset after {i} sprayed addresses"
                );
                while g.allow_rate(flooder) {}
                drained = before;
            }
        };
        for i in 0..(SHARDS * SHARD_CAP * 2) as u32 {
            let a = IpAddr::from((0x0a00_0000u32 + i).to_be_bytes());
            let _ = g.allow_rate(a);
            if i % 1024 == 0 {
                flooder_limited(i);
            }
        }
        flooder_limited(u32::MAX);
        // Memory stays bounded.
        let n: usize = g.buckets.iter().map(|b| b.lock().unwrap().len()).sum();
        assert!(n <= SHARDS * SHARD_CAP, "{n}");
    }

    #[test]
    fn ipv6_clients_share_a_bucket_per_64() {
        let g = Gate::new([0; 32], false, Trust::default());
        g.set_rate(1);
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2:ffff::7".parse().unwrap();
        assert!(g.allow_rate(a) && g.allow_rate(a));
        assert!(!g.allow_rate(b), "same /64, same bucket");
        assert!(g.allow_rate("2001:db8:1:3::1".parse().unwrap()));
    }

    fn trust() -> Trust {
        Trust {
            proxies: vec![Net::parse("127.0.0.0/8").unwrap()],
            ..Trust::default()
        }
    }

    #[test]
    fn unknown_clients_share_one_bucket_and_never_the_proxys() {
        let g = Gate::new([0; 32], false, trust());
        g.set_rate(1);
        let req = |xff: &[u8]| {
            let mut r = Request::new(axum::body::Body::empty());
            r.headers_mut()
                .insert("x-forwarded-for", HeaderValue::from_bytes(xff).unwrap());
            r.extensions_mut()
                .insert(axum::extract::ConnectInfo(SocketAddr::from((
                    [127, 0, 0, 1],
                    4000,
                ))));
            r
        };
        let limited = |r: &Request| matches!(g.check(RATE, r), Verdict::Answer(_));
        let mut n = 0;
        while !limited(&req(b"203.0.113.5, \xff")) {
            n += 1;
            assert!(n < 1000, "the unknown bucket never ran out");
        }
        // Every unknown client shares that bucket...
        assert!(limited(&req(b"junk")));
        // ...a client to the right of a non-ASCII line keeps its own...
        assert!(!limited(&req(b"\xff, 198.51.100.7")));
        // ...and the proxy's address was never counted.
        assert!(g.allow_rate("127.0.0.1".parse().unwrap()));
    }

    /// The shared table: the edge's copy of the rule runs the same cases.
    #[test]
    fn forwarded_addresses_follow_the_shared_table() {
        let table = include_str!("../tests/forwarded_for.cases");
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let mut n = 0;
        for case in table
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let mut parts = case.split('|');
            let mut head = parts.next().unwrap().split_whitespace();
            let t = Trust {
                proxies: vec![
                    Net::parse("127.0.0.0/8").unwrap(),
                    Net::parse("::1").unwrap(),
                ],
                hops: head.next().unwrap().parse().unwrap(),
                ..Trust::default()
            };
            let peer = ip(head.next().unwrap());
            let want = match head.next().unwrap() {
                "unknown" => None,
                a => Some(ip(a)),
            };
            let mut h = HeaderMap::new();
            for line in parts {
                let v = axum::http::HeaderValue::from_bytes(&unescape(line.trim())).unwrap();
                h.append("x-forwarded-for", v);
            }
            assert_eq!(t.client(&h, Some(peer)), want, "case: {case}");
            n += 1;
        }
        assert!(n >= 20, "the table was read ({n} cases)");
        // No connection info: unknown.
        assert_eq!(trust().client(&HeaderMap::new(), None), None);
    }

    /// `\xHH` as a raw byte.
    fn unescape(s: &str) -> Vec<u8> {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i..].starts_with(b"\\x") {
                out.push(u8::from_str_radix(&s[i + 2..i + 4], 16).unwrap());
                i += 4;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        out
    }
}
