//! The fake-crawler check: a client whose `User-Agent` claims a search
//! engine's crawler must pass forward-confirmed reverse DNS (the address's
//! PTR name is under the crawler's published domain, and that name
//! resolves back to the address), the check the search engines document.
//!
//! * **Off the request path:** a request only reads the cache. An unknown
//!   address is looked up on a blocking thread after the request has been
//!   answered (at most [`MAX_INFLIGHT`] lookups at once; more simply wait
//!   for the next request), so DNS never delays a page.
//! * **Flagged, not banned:** a failure is counted, logged once per
//!   address and cache period, and marked on the request
//!   ([`Claim`] in its extensions) for handlers that care (analytics,
//!   the sitemap's trust). The request itself is served as usual.
//! * **Room for Web Bot Auth:** [`Proof`] names how a claim was proved;
//!   HTTP message signatures (`Signature-Agent`, RFC 9421) will be a second
//!   proof checked before DNS, without changing the cache or the flag.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A crawler that can be proved by reverse DNS: the `User-Agent` token it
/// sends and the domains its addresses' names are under.
#[derive(Debug, PartialEq, Eq)]
pub struct Crawler {
    pub name: &'static str,
    token: &'static str,
    domains: &'static [&'static str],
}

const GOOGLE: &[&str] = &["googlebot.com", "google.com", "googleusercontent.com"];

/// The crawlers whose operators publish a reverse-DNS check. Crawlers
/// proved only by published address lists (DuckDuckBot, some social
/// previews) are not claimed here.
pub const CRAWLERS: &[Crawler] = &[
    Crawler {
        name: "Googlebot",
        token: "Googlebot",
        domains: GOOGLE,
    },
    Crawler {
        name: "Google-InspectionTool",
        token: "Google-InspectionTool",
        domains: GOOGLE,
    },
    Crawler {
        name: "GoogleOther",
        token: "GoogleOther",
        domains: GOOGLE,
    },
    Crawler {
        name: "Bingbot",
        token: "bingbot",
        domains: &["search.msn.com"],
    },
    Crawler {
        name: "Applebot",
        token: "Applebot",
        domains: &["applebot.apple.com"],
    },
    Crawler {
        name: "YandexBot",
        token: "YandexBot",
        domains: &["yandex.ru", "yandex.net", "yandex.com"],
    },
    Crawler {
        name: "Baiduspider",
        token: "Baiduspider",
        domains: &["baidu.com", "baidu.jp"],
    },
];

/// The crawler a `User-Agent` claims to be.
pub fn claimed(user_agent: &str) -> Option<&'static Crawler> {
    CRAWLERS.iter().find(|c| user_agent.contains(c.token))
}

/// How a claim was proved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// Forward-confirmed reverse DNS.
    ReverseDns,
}

/// What is known of a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Verified(Proof),
    /// The address is not the claimed crawler's: flagged.
    Failed,
    /// Not known yet (a lookup is on its way).
    Pending,
}

/// Put in a request's extensions when its client claims to be a crawler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    pub crawler: &'static str,
    pub verdict: Verdict,
}

/// Name lookups, so tests can give their own.
pub trait Resolve: Send + Sync {
    /// The address's PTR name.
    fn reverse(&self, ip: IpAddr) -> Option<String>;
    /// The name's addresses.
    fn forward(&self, host: &str) -> Vec<IpAddr>;
}

/// Whether `ip` is `crawler`'s: its name is one of the crawler's domains
/// or under one, and that name resolves back to `ip`.
pub fn confirm(resolver: &dyn Resolve, crawler: &Crawler, ip: IpAddr) -> bool {
    let Some(host) = resolver.reverse(ip) else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let under = crawler
        .domains
        .iter()
        .any(|d| host == *d || host.strip_suffix(d).is_some_and(|rest| rest.ends_with('.')));
    under && resolver.forward(&host).contains(&ip)
}

/// How long a verdict is kept.
const VERIFIED_FOR: Duration = Duration::from_secs(24 * 3600);
const FAILED_FOR: Duration = Duration::from_secs(3600);
/// A lookup that never came back is tried again after this.
const PENDING_FOR: Duration = Duration::from_secs(60);
/// Lookups at once.
pub const MAX_INFLIGHT: usize = 8;
const SHARDS: usize = 8;
const SHARD_CAP: usize = 2048;

#[derive(Debug, Clone, Copy)]
struct Entry {
    verdict: Verdict,
    at: Instant,
}

/// The cache of verdicts and the lookups in flight.
pub struct Checker {
    resolver: Arc<dyn Resolve>,
    cache: [Mutex<HashMap<IpAddr, Entry>>; SHARDS],
    inflight: AtomicUsize,
    verified: AtomicU64,
    flagged: AtomicU64,
}

impl Checker {
    pub fn new(resolver: Arc<dyn Resolve>) -> Arc<Checker> {
        Arc::new(Checker {
            resolver,
            cache: std::array::from_fn(|_| Mutex::new(HashMap::new())),
            inflight: AtomicUsize::new(0),
            verified: AtomicU64::new(0),
            flagged: AtomicU64::new(0),
        })
    }

    /// Verified and flagged claims since the start.
    pub fn counts(&self) -> (u64, u64) {
        (
            self.verified.load(Ordering::Relaxed),
            self.flagged.load(Ordering::Relaxed),
        )
    }

    fn shard(&self, ip: IpAddr) -> &Mutex<HashMap<IpAddr, Entry>> {
        let b = match ip {
            IpAddr::V4(a) => a.octets()[3],
            IpAddr::V6(a) => a.octets()[15],
        };
        &self.cache[b as usize % SHARDS]
    }

    /// What is known of `ip`'s claim, from the cache only. `None` when
    /// nothing is: the caller then runs [`Checker::look_up`] after
    /// answering the request.
    pub fn verdict(&self, ip: IpAddr) -> Option<Verdict> {
        let now = Instant::now();
        let map = self.shard(ip).lock().unwrap_or_else(|p| p.into_inner());
        let e = map.get(&ip)?;
        let fresh = match e.verdict {
            Verdict::Verified(_) => VERIFIED_FOR,
            Verdict::Failed => FAILED_FOR,
            Verdict::Pending => PENDING_FOR,
        };
        (now.duration_since(e.at) < fresh).then_some(e.verdict)
    }

    /// Starts a lookup for `ip` unless its verdict is known, one is
    /// running or the limit is reached (on a Tokio runtime; a blocking thread does the DNS).
    pub fn look_up(self: &Arc<Self>, crawler: &'static Crawler, ip: IpAddr) {
        // Known, or asked already by a request a moment ago.
        if self.verdict(ip).is_some() {
            return;
        }
        if self.inflight.fetch_add(1, Ordering::AcqRel) >= MAX_INFLIGHT {
            self.inflight.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        self.store(ip, Verdict::Pending);
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            let ok = confirm(me.resolver.as_ref(), crawler, ip);
            me.finish(crawler, ip, ok);
            me.inflight.fetch_sub(1, Ordering::AcqRel);
        });
    }

    /// Records a lookup's result.
    fn finish(&self, crawler: &Crawler, ip: IpAddr, ok: bool) {
        if ok {
            self.verified.fetch_add(1, Ordering::Relaxed);
            self.store(ip, Verdict::Verified(Proof::ReverseDns));
        } else {
            self.flagged.fetch_add(1, Ordering::Relaxed);
            self.store(ip, Verdict::Failed);
            crate::log::warn(&format!(
                "fake crawler: {ip} claims to be {} but its reverse DNS does not confirm it \
                 (flagged, not refused)",
                crawler.name
            ));
        }
    }

    fn store(&self, ip: IpAddr, verdict: Verdict) {
        let mut map = self.shard(ip).lock().unwrap_or_else(|p| p.into_inner());
        if map.len() >= SHARD_CAP && !map.contains_key(&ip) {
            map.clear();
        }
        map.insert(
            ip,
            Entry {
                verdict,
                at: Instant::now(),
            },
        );
    }
}

/// The system's resolver (`getnameinfo`, `getaddrinfo`).
pub fn system_resolver() -> Arc<dyn Resolve> {
    Arc::new(System)
}

struct System;

impl Resolve for System {
    fn reverse(&self, ip: IpAddr) -> Option<String> {
        reverse_name(ip)
    }

    fn forward(&self, host: &str) -> Vec<IpAddr> {
        use std::net::ToSocketAddrs as _;
        (host, 0)
            .to_socket_addrs()
            .map(|a| a.map(|s| s.ip()).collect())
            .unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
fn reverse_name(ip: IpAddr) -> Option<String> {
    let mut host = [0 as libc::c_char; 1025];
    // SAFETY: the socket address is fully initialised for its family and
    // its length passed with it; `host` is a writable buffer of the length
    // passed, and getnameinfo NUL-terminates what it writes there.
    let rc = unsafe {
        match ip {
            IpAddr::V4(a) => {
                let mut s: libc::sockaddr_in = std::mem::zeroed();
                s.sin_family = libc::AF_INET as libc::sa_family_t;
                s.sin_addr.s_addr = u32::from_ne_bytes(a.octets());
                libc::getnameinfo(
                    (&s as *const libc::sockaddr_in).cast(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                    host.as_mut_ptr(),
                    host.len() as libc::socklen_t,
                    std::ptr::null_mut(),
                    0,
                    libc::NI_NAMEREQD,
                )
            }
            IpAddr::V6(a) => {
                let mut s: libc::sockaddr_in6 = std::mem::zeroed();
                s.sin6_family = libc::AF_INET6 as libc::sa_family_t;
                s.sin6_addr.s6_addr = a.octets();
                libc::getnameinfo(
                    (&s as *const libc::sockaddr_in6).cast(),
                    std::mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
                    host.as_mut_ptr(),
                    host.len() as libc::socklen_t,
                    std::ptr::null_mut(),
                    0,
                    libc::NI_NAMEREQD,
                )
            }
        }
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: getnameinfo succeeded, so `host` holds a NUL-terminated name.
    let name = unsafe { std::ffi::CStr::from_ptr(host.as_ptr()) };
    name.to_str().ok().map(str::to_string)
}

#[cfg(not(target_os = "linux"))]
fn reverse_name(_ip: IpAddr) -> Option<String> {
    None
}
