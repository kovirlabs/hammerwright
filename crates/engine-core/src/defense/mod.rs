//! Passive defences on the public listener (DECISIONS.md, "Closed-world
//! routing and the fake-crawler check (2026-12-02)").
//!
//! * **Closed-world routing.** The engine knows every real URL: the
//!   published files, its own reserved paths and the routes it renders. A
//!   request that finds none of them is a miss, and a miss is classified:
//!   a **typo** (under one of the site's own top-level prefixes), a
//!   **stray** (anything else plausible), or **impossible** (a probe for
//!   software this site doesn't run: `.php`, `.asp`, `/.env`, `/.git/`,
//!   `wp-*`, `/phpmyadmin` and the like, [`Probe`]).
//! * **The reflex list.** One impossible hit marks the client: the engine
//!   writes a marker file named after the address into the reflex folder,
//!   and the front door (Caddy's `file` matcher, `deploy/hammerwright-
//!   site.caddy`) answers that client's next misses with the site's 404
//!   page without waking the engine. Bans are short (15 minutes, doubling
//!   for a client caught again within a day, at most 4 hours), never
//!   permanent, and cover one class of path only: misses (a `GET` with no
//!   published file). Published pages, the engine's routes and forms stay
//!   reachable, so neighbours sharing the address behind carrier-grade NAT
//!   lose nothing they could have had.
//! * **The fake-crawler check** ([`crawler`]): a client that claims to be
//!   a search engine's crawler must pass forward-confirmed reverse DNS.
//!
//! **Passive only:** the engine observes requests for paths that don't
//! exist. It never adds decoy links or pages for suspected clients.
//!
//! **Cost:** nothing on a request that finds its file or route. A miss
//! costs a few string comparisons (and, once a minute, one read of the
//! output folder's top level); a new ban one small file write.

pub mod crawler;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::Request;
use serde::Deserialize;

use crate::control::Trust;

/// `[defense]` in site.toml.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Classify misses and write the reflex list.
    pub closed_world: bool,
    /// Probe classes this site really has (a site that serves PHP files
    /// beside the engine: `["php"]`): never treated as impossible.
    /// Names: [`Probe::name`].
    pub allow: Vec<String>,
    /// A first ban, in minutes; each repeat within a day doubles it.
    pub ban_minutes: u64,
    /// The longest ban, in minutes.
    pub max_ban_minutes: u64,
    /// Check clients that claim to be a search engine's crawler
    /// (forward-confirmed reverse DNS, [`crawler`]).
    pub verify_crawlers: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            closed_world: true,
            allow: Vec::new(),
            ban_minutes: 15,
            max_ban_minutes: 240,
            verify_crawlers: true,
        }
    }
}

impl Config {
    /// Checks the probe names.
    pub fn validate(&self) -> Result<(), String> {
        for a in &self.allow {
            if Probe::from_name(a).is_none() {
                return Err(format!(
                    "[defense] allow: unknown probe class {a:?} (known: {})",
                    Probe::ALL.map(Probe::name).join(", ")
                ));
            }
        }
        if self.ban_minutes == 0 || self.max_ban_minutes < self.ban_minutes {
            return Err(
                "[defense] ban_minutes must be at least 1 and at most max_ban_minutes".into(),
            );
        }
        Ok(())
    }
}

/// A class of path no site built with the engine has, unless the site
/// says so (`[defense] allow`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Probe {
    /// `wp-admin`, `wp-content`, `wp-includes`, `wp-json`, `wp-config*`,
    /// `wp-*.php` and `xmlrpc.php`.
    WordPress,
    /// `phpmyadmin`, `myadmin`, `adminer` and their versions.
    DbAdmin,
    /// Version-control folders: `.git`, `.svn`, `.hg`, `.bzr`.
    Vcs,
    /// Secrets and server files: `.env*`, `.aws`, `.ssh`, `.htaccess`,
    /// `.htpasswd`, `.npmrc`, `.docker`.
    Secrets,
    /// `.php` and its kin (`.php5`, `.phtml`, `.phar`).
    Php,
    /// `.asp`, `.aspx`, `.ashx`, `.asmx`, `.axd`.
    Asp,
    /// `.jsp`, `.jspx`, `.do`, `.action`.
    Jsp,
    /// `cgi-bin`, `.cgi`, `.pl`.
    Cgi,
    /// A wrong door token or enrolment link on a name other than the
    /// public origin ([`crate::door`]); never a path.
    Door,
}

impl Probe {
    pub const ALL: [Probe; 9] = [
        Probe::WordPress,
        Probe::DbAdmin,
        Probe::Vcs,
        Probe::Secrets,
        Probe::Php,
        Probe::Asp,
        Probe::Jsp,
        Probe::Cgi,
        Probe::Door,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Probe::WordPress => "wordpress",
            Probe::DbAdmin => "db-admin",
            Probe::Vcs => "vcs",
            Probe::Secrets => "secrets",
            Probe::Php => "php",
            Probe::Asp => "asp",
            Probe::Jsp => "jsp",
            Probe::Cgi => "cgi",
            Probe::Door => "door",
        }
    }

    pub fn from_name(s: &str) -> Option<Probe> {
        Probe::ALL.into_iter().find(|p| p.name() == s)
    }

    fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

/// What a request with no file, route or redirect was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Miss {
    /// Under one of the site's own top-level prefixes: likely a mistyped
    /// or outdated link.
    Typo,
    /// Not under a known prefix, but nothing impossible either.
    Stray,
    /// A probe for software the site doesn't run.
    Impossible(Probe),
}

/// The probe class of a URL path, if it has one. Case-insensitive; the
/// path is matched as sent (percent-encoded bytes are not decoded, so an
/// encoded probe is at worst a stray, never a false ban).
pub fn probe(path: &str) -> Option<Probe> {
    let mut found = None;
    let mut segments = path.split('/').filter(|s| !s.is_empty()).peekable();
    while let Some(seg) = segments.next() {
        let last = segments.peek().is_none();
        if let Some(p) = segment_probe(seg, last) {
            // The most specific class wins: WordPress's `wp-login.php` is
            // WordPress, not PHP.
            if found.is_none_or(|f: Probe| (p as u32) < (f as u32)) {
                found = Some(p);
            }
        }
    }
    found
}

fn segment_probe(seg: &str, last: bool) -> Option<Probe> {
    let lower = seg.to_ascii_lowercase();
    let s = lower.as_str();
    // WordPress's own names only: a post's slug may well start `wp-`.
    if matches!(
        s,
        "wp-admin" | "wp-content" | "wp-includes" | "wp-json" | "xmlrpc.php"
    ) || s.starts_with("wp-config")
        || (s.starts_with("wp-") && s.ends_with(".php"))
    {
        return Some(Probe::WordPress);
    }
    if s.starts_with("phpmyadmin") || s == "myadmin" || s == "adminer" {
        return Some(Probe::DbAdmin);
    }
    if matches!(s, ".git" | ".svn" | ".hg" | ".bzr") {
        return Some(Probe::Vcs);
    }
    if s == ".env"
        || s.starts_with(".env.")
        || matches!(
            s,
            ".aws" | ".ssh" | ".htaccess" | ".htpasswd" | ".npmrc" | ".docker"
        )
    {
        return Some(Probe::Secrets);
    }
    if s == "cgi-bin" {
        return Some(Probe::Cgi);
    }
    let ext = s.rsplit_once('.').map(|(_, e)| e)?;
    // Extensions count on the last segment, and on a middle one only for
    // the script kinds (`/index.php/admin`, path info).
    match ext {
        "php" | "php3" | "php4" | "php5" | "php7" | "phtml" | "phar" => Some(Probe::Php),
        "asp" | "aspx" | "ashx" | "asmx" | "axd" => Some(Probe::Asp),
        "jsp" | "jspx" => Some(Probe::Jsp),
        "do" | "action" if last => Some(Probe::Jsp),
        "cgi" => Some(Probe::Cgi),
        "pl" if last => Some(Probe::Cgi),
        _ => None,
    }
}

/// How often the output folder's top level is read again for the typo
/// prefixes (publishes add folders).
const PREFIX_TTL: Duration = Duration::from_secs(60);

/// The engine's own top-level paths: always the site's own.
pub const RESERVED: [&str; 5] = ["admin", "account", "api", "_engine", "media"];

/// The closed world of one site: what it has, the reflex list, the
/// crawler check. Shared (`Arc`) between the server and its timers.
pub struct Defense {
    /// `[defense] closed_world`: off, misses are neither sorted nor acted on.
    closed: bool,
    allowed: u32,
    root: PathBuf,
    prefixes: RwLock<(Option<Instant>, Arc<HashSet<String>>)>,
    trust: OnceLock<Trust>,
    pub reflex: Reflex,
    pub crawlers: Option<Arc<crawler::Checker>>,
    typos: AtomicU64,
    strays: AtomicU64,
    probes: AtomicU64,
}

impl std::fmt::Debug for Defense {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Defense").finish_non_exhaustive()
    }
}

/// The closed world's counters since the start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Counts {
    pub typos: u64,
    pub strays: u64,
    pub probes: u64,
    pub bans: u64,
    pub crawlers_verified: u64,
    pub crawlers_flagged: u64,
}

impl Defense {
    /// `root`: the output folder (its top-level names are the site's
    /// prefixes). `reflex_dir`: where the front door reads the reflex list
    /// (`None`: bans are kept in memory only, as in `engine dev`).
    pub fn new(cfg: &Config, root: &Path, reflex_dir: Option<PathBuf>) -> Arc<Defense> {
        let allowed = cfg
            .allow
            .iter()
            .filter_map(|a| Probe::from_name(a))
            .fold(0, |m, p| m | p.bit());
        Arc::new(Defense {
            closed: cfg.closed_world,
            allowed,
            root: root.to_path_buf(),
            prefixes: RwLock::new((None, Arc::new(HashSet::new()))),
            trust: OnceLock::new(),
            reflex: Reflex::new(
                reflex_dir,
                Duration::from_secs(cfg.ban_minutes * 60),
                Duration::from_secs(cfg.max_ban_minutes * 60),
            ),
            crawlers: cfg
                .verify_crawlers
                .then(|| crawler::Checker::new(crawler::system_resolver())),
            typos: AtomicU64::new(0),
            strays: AtomicU64::new(0),
            probes: AtomicU64::new(0),
        })
    }

    /// Who the client is behind a proxy (the control room's rule). Set
    /// once; without it the peer is the client.
    pub fn set_trust(&self, trust: Trust) {
        let _ = self.trust.set(trust);
    }

    fn trust(&self) -> &Trust {
        static NONE: OnceLock<Trust> = OnceLock::new();
        self.trust
            .get()
            .unwrap_or_else(|| NONE.get_or_init(Trust::default))
    }

    /// The client's address of a request.
    pub fn client(&self, req: &Request) -> Option<IpAddr> {
        let peer = req
            .extensions()
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .map(|c| c.0.ip());
        self.trust().client(req.headers(), peer)
    }

    /// The probe class of `path`, unless the site has that class.
    pub fn impossible(&self, path: &str) -> Option<Probe> {
        if !self.closed {
            return None;
        }
        probe(path).filter(|p| self.allowed & p.bit() == 0)
    }

    /// The class of a miss at `path`.
    pub fn classify(&self, path: &str) -> Miss {
        if let Some(p) = self.impossible(path) {
            return Miss::Impossible(p);
        }
        let first = path.trim_start_matches('/').split('/').next().unwrap_or("");
        if first.is_empty() || RESERVED.contains(&first) || self.prefixes().contains(first) {
            Miss::Typo
        } else {
            Miss::Stray
        }
    }

    /// The output folder's top-level names, read again once a minute.
    fn prefixes(&self) -> Arc<HashSet<String>> {
        {
            let p = self.prefixes.read().unwrap_or_else(|p| p.into_inner());
            if p.0.is_some_and(|at| at.elapsed() < PREFIX_TTL) {
                return p.1.clone();
            }
        }
        let names: HashSet<String> = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| !n.starts_with('.'))
            .map(|n| match n.strip_suffix(".html") {
                Some(stem) => stem.to_string(),
                None => n,
            })
            .collect();
        let names = Arc::new(names);
        *self.prefixes.write().unwrap_or_else(|p| p.into_inner()) =
            (Some(Instant::now()), names.clone());
        names
    }

    /// A request found no file, route or redirect: counts it, and bans the
    /// client when the path is impossible. Returns the class (`Stray`,
    /// uncounted, with the closed world off).
    pub fn miss(&self, req: &Request) -> Miss {
        let path = req.uri().path();
        if !self.closed {
            return Miss::Stray;
        }
        let m = self.classify(path);
        match m {
            Miss::Typo => self.typos.fetch_add(1, Ordering::Relaxed),
            Miss::Stray => self.strays.fetch_add(1, Ordering::Relaxed),
            Miss::Impossible(p) => {
                self.probes.fetch_add(1, Ordering::Relaxed);
                if let Some(ip) = self.client(req) {
                    self.strike(ip, p, path);
                }
                0
            }
        };
        m
    }

    /// A wrong door proof ([`crate::door`]): the client is banned like a
    /// probe, unless the site lists `door` in `[defense] allow`.
    pub fn door_strike(&self, req: &Request) {
        if !self.closed || self.allowed & Probe::Door.bit() != 0 {
            return;
        }
        self.probes.fetch_add(1, Ordering::Relaxed);
        if let Some(ip) = self.client(req) {
            self.strike(ip, Probe::Door, req.uri().path());
        }
    }

    /// Bans `ip` after a probe (never this machine or a trusted proxy:
    /// banning the front door's own address would ban everyone).
    fn strike(&self, ip: IpAddr, p: Probe, path: &str) {
        if ip.is_loopback() || ip.is_unspecified() || self.trust().is_proxy(ip) {
            return;
        }
        if let Some(d) = self.reflex.ban(ip, self.trust().key(ip)) {
            crate::log::info(&format!(
                "closed world: {ip} refused misses for {} min after a {} probe ({})",
                d.as_secs() / 60,
                p.name(),
                crate::log::scrub(&path.chars().take(120).collect::<String>()),
            ));
        }
    }

    pub fn counts(&self) -> Counts {
        let (verified, flagged) = self
            .crawlers
            .as_ref()
            .map(|c| c.counts())
            .unwrap_or_default();
        Counts {
            typos: self.typos.load(Ordering::Relaxed),
            strays: self.strays.load(Ordering::Relaxed),
            probes: self.probes.load(Ordering::Relaxed),
            bans: self.reflex.bans.load(Ordering::Relaxed),
            crawlers_verified: verified,
            crawlers_flagged: flagged,
        }
    }
}

/// How long a client's strikes are remembered: a ban within this time of
/// the last one is doubled.
const STRIKE_MEMORY: Duration = Duration::from_secs(24 * 3600);
/// Clients remembered at once (memory stays bounded under a flood of
/// addresses): when full, the expired ones are forgotten, then the
/// oldest.
const MAX_CLIENTS: usize = 8192;

#[derive(Debug, Clone)]
struct Ban {
    until: Instant,
    last: Instant,
    strikes: u32,
    /// The exact addresses whose markers were written (an IPv6 client is
    /// keyed by its prefix but Caddy matches whole addresses).
    marked: Vec<IpAddr>,
}

/// The reflex list: bans in memory and, with a folder, one marker file per
/// banned address for the front door. A marker holds its expiry (Unix
/// seconds) for people; the front door only asks whether it exists, and
/// the engine removes it when the ban ends ([`Reflex::sweep`]).
pub struct Reflex {
    dir: Option<PathBuf>,
    base: Duration,
    max: Duration,
    clients: Mutex<HashMap<IpAddr, Ban>>,
    bans: AtomicU64,
}

impl Reflex {
    pub fn new(dir: Option<PathBuf>, base: Duration, max: Duration) -> Reflex {
        Reflex {
            dir,
            base,
            max,
            clients: Mutex::new(HashMap::new()),
            bans: AtomicU64::new(0),
        }
    }

    /// The reflex folder, if bans reach the front door.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Bans `ip` (counted under `key`, its IPv6 prefix): a new ban's
    /// length, or `None` when it was banned already. `None` too for an
    /// address that a marker can't name.
    pub fn ban(&self, ip: IpAddr, key: IpAddr) -> Option<Duration> {
        self.ban_at(ip, key, Instant::now())
    }

    fn ban_at(&self, ip: IpAddr, key: IpAddr, now: Instant) -> Option<Duration> {
        let mut clients = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        if clients.len() >= MAX_CLIENTS && !clients.contains_key(&key) {
            self.forget(&mut clients, now);
        }
        let ban = clients.entry(key).or_insert(Ban {
            until: now,
            last: now,
            strikes: 0,
            marked: Vec::new(),
        });
        if ban.until > now {
            // Banned already: a new address within the same prefix gets
            // its own marker for the rest of the ban.
            if !ban.marked.contains(&ip) && ban.marked.len() < 16 {
                self.mark(ip, ban.until, now);
                ban.marked.push(ip);
            }
            return None;
        }
        if now.duration_since(ban.last) > STRIKE_MEMORY {
            ban.strikes = 0;
        }
        ban.strikes = ban.strikes.saturating_add(1);
        let d = self
            .base
            .saturating_mul(1u32 << (ban.strikes - 1).min(16))
            .min(self.max);
        ban.until = now + d;
        ban.last = now;
        self.unmark(&ban.marked);
        ban.marked.clear();
        self.mark(ip, ban.until, now);
        ban.marked.push(ip);
        self.bans.fetch_add(1, Ordering::Relaxed);
        Some(d)
    }

    /// Whether `key` is banned now.
    pub fn is_banned(&self, key: IpAddr) -> bool {
        let now = Instant::now();
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&key)
            .is_some_and(|b| b.until > now)
    }

    /// Ends the bans that ran out (their markers go) and forgets clients
    /// with no strike in a day. Run once a minute.
    pub fn sweep(&self) {
        self.sweep_at(Instant::now());
    }

    fn sweep_at(&self, now: Instant) {
        let mut clients = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        clients.retain(|_, b| {
            if b.until <= now && !b.marked.is_empty() {
                self.unmark(&b.marked);
                b.marked.clear();
            }
            now.duration_since(b.last) <= STRIKE_MEMORY
        });
    }

    /// Removes every marker (at the start and at the end of `engine
    /// serve`: a ban never outlives the process that made it, so a site
    /// that sleeps keeps no stale bans).
    pub fn clear(&self) {
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values_mut()
            .for_each(|b| {
                b.until = b.last;
                b.marked.clear();
            });
        let Some(dir) = &self.dir else { return };
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            if name.to_str().is_some_and(|n| n.parse::<IpAddr>().is_ok()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    fn forget(&self, clients: &mut HashMap<IpAddr, Ban>, now: Instant) {
        clients.retain(|_, b| b.until > now);
        if clients.len() >= MAX_CLIENTS {
            let mut by_age: Vec<(Instant, IpAddr)> =
                clients.iter().map(|(k, b)| (b.last, *k)).collect();
            by_age.sort_unstable();
            for (_, k) in by_age.into_iter().take(MAX_CLIENTS / 4) {
                if let Some(b) = clients.remove(&k) {
                    self.unmark(&b.marked);
                }
            }
        }
    }

    fn mark(&self, ip: IpAddr, until: Instant, now: Instant) {
        let Some(dir) = &self.dir else { return };
        let expires = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
            + until.duration_since(now).as_secs();
        let file = dir.join(ip.to_string());
        if let Err(e) = std::fs::write(&file, format!("{expires}\n")) {
            crate::log::warn(&format!("closed world: writing {}: {e}", file.display()));
        }
    }

    fn unmark(&self, ips: &[IpAddr]) {
        let Some(dir) = &self.dir else { return };
        for ip in ips {
            let _ = std::fs::remove_file(dir.join(ip.to_string()));
        }
    }
}

/// Puts the client's address ([`crate::control::ClientAddr`], by the trust
/// rule) in the request's extensions, then checks crawler claims
/// ([`crawler`]): the cache is read, the verdict put in the extensions
/// ([`crawler::Claim`]), and an unknown address looked up after the answer
/// is ready.
pub(crate) async fn client_layer(
    axum::extract::State(d): axum::extract::State<Arc<Defense>>,
    mut req: Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let claim = req
        .headers()
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .and_then(crawler::claimed);
    let Some(ip) = d.client(&req) else {
        req.extensions_mut().insert(crate::control::ClientUnknown);
        return next.run(req).await;
    };
    req.extensions_mut().insert(crate::control::ClientAddr {
        ip,
        net: d.trust().key(ip),
    });
    let (Some(c), Some(crawler)) = (&d.crawlers, claim) else {
        return next.run(req).await;
    };
    let known = c.verdict(ip);
    req.extensions_mut().insert(crawler::Claim {
        crawler: crawler.name,
        verdict: known.unwrap_or(crawler::Verdict::Pending),
    });
    let resp = next.run(req).await;
    if known.is_none() {
        c.look_up(crawler, ip);
    }
    resp
}

#[cfg(test)]
mod tests;
