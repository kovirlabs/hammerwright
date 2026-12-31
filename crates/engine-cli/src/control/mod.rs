//! The control room: the operators' capsule (DECISIONS.md, "The control
//! room (2026-11-30)"; docs, "The control room").
//!
//! The site's half of the control room. Operators use the room itself
//! (`engine control-room serve`, [`capsule`], D010): its own process,
//! store and WireGuard door, reaching each site through its control
//! socket ([`socket`]). The in-site door (`[control] listen`, its
//! sessions, D013's `[control] origin`) is retired.
//!
//! * [`ControlRoom`] holds the levers and the readings. Everything it shows
//!   is in memory (the compartments, the gate, a ring of recent samples,
//!   the last job counts), so it answers with the database down.
//! * **Reserved capacity:** its own thread and runtime (the control
//!   socket, the sampler), its own small database pool
//!   ([`engine_db::Db::reserved`]), no compartment, no render slot.
//! * **Break-glass:** the host credential ([`key`]) authenticates
//!   `engine control` on the control socket, which admits the site's
//!   owner and the room's group only; it needs no database.
//! * **Every lever is audited**: in the audit log when the database
//!   answers, else in `control-audit.jsonl` (0600, append-only) in the
//!   control room's state folder ([`key::state_dir`]), replayed into the
//!   audit log once it answers again.

pub mod capsule;
pub(crate) mod cli;
pub mod key;
pub mod levers;
mod share;
pub mod socket;
pub mod view;

use std::collections::{BTreeMap, VecDeque};
use std::io::Write as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use engine_core::compartments::{Compartment, Pressure, Registry, Status};
use engine_core::control::{Counts, Gate, Mode, Net};
use engine_db::{Db, Pools};
use engine_lifecycle::{Actor, ActorKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use key::HostKey;
use levers::{Lever, Pausable};

/// Samples kept for the graphs: one a second, five minutes.
pub const SAMPLES: usize = 300;
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// `[control]` in site.toml.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlConfig {
    /// Revoke-all (and, as they land, restore and failover) needs a second
    /// operator's approval.
    #[serde(default)]
    pub two_person: bool,
    /// Database connections held for the control room alone.
    #[serde(default = "default_reserved")]
    pub reserved_connections: u32,
    /// Peers whose `X-Forwarded-For` names the client (blocks, the rate
    /// limit, the "under attack" pass, the audit log).
    /// Default: this machine when `[auth] behind_proxy` is on (Caddy, the
    /// front door, on the same host), else nobody.
    #[serde(default)]
    pub trusted_proxies: Option<Vec<String>>,
    /// Trusted proxies that append to `X-Forwarded-For` in a row.
    #[serde(default = "default_hops")]
    pub proxy_hops: usize,
    /// IPv6 clients share a rate-limit bucket per prefix of this length.
    #[serde(default = "default_v6")]
    pub ipv6_prefix: u8,
}

fn default_hops() -> usize {
    1
}
fn default_v6() -> u8 {
    64
}

fn default_reserved() -> u32 {
    2
}

impl Default for ControlConfig {
    fn default() -> Self {
        toml::from_str("").expect("defaults")
    }
}

impl ControlConfig {
    pub fn from_site(t: Option<&toml::Table>) -> Result<ControlConfig> {
        let c: ControlConfig = match t {
            Some(t) => retired(t)?
                .try_into()
                .map_err(|e| anyhow::anyhow!("[control]: {e}"))?,
            None => ControlConfig::default(),
        };
        if c.reserved_connections == 0 || c.reserved_connections > 16 {
            anyhow::bail!("[control] reserved_connections must be 1 to 16");
        }
        if c.proxy_hops == 0 || c.proxy_hops > 8 {
            anyhow::bail!("[control] proxy_hops must be 1 to 8");
        }
        if !(32..=128).contains(&c.ipv6_prefix) {
            anyhow::bail!("[control] ipv6_prefix must be 32 to 128");
        }
        Ok(c)
    }
}

/// `[control]` without the in-site door's retired keys (D010); `listen`
/// and `origin` fail. `validate` has already warned about the others.
fn retired(t: &toml::Table) -> Result<toml::Table> {
    engine_core::config::control_retired(t)
        .map(|(t, _)| t)
        .map_err(|e| anyhow::anyhow!(e))
}

/// What an operator is.
#[derive(Debug, Clone, Serialize)]
pub struct Operator {
    /// Who: `alice (control room)`, `bob (shell)`.
    pub name: String,
    pub user_id: Option<i64>,
}

impl Operator {
    pub fn actor(&self) -> Actor {
        Actor::new(ActorKind::Operator, Some(self.name.clone()))
    }
}

/// The levers' state, kept in `control.json` ([`key::state_dir`]) so a restart keeps
/// the operators' changes (manual over automatic).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub blocks: Vec<Net>,
    #[serde(default)]
    pub rate: u32,
    #[serde(default)]
    pub challenge: bool,
    #[serde(default)]
    pub shed: u8,
    #[serde(default)]
    pub hold: bool,
    /// Compartments an operator switched off (or paused), with the reason.
    #[serde(default)]
    pub off: BTreeMap<String, String>,
    #[serde(default)]
    pub publishing_paused: bool,
}

impl Saved {
    fn is_default(&self) -> bool {
        self.mode == Mode::Normal
            && self.blocks.is_empty()
            && self.rate == 0
            && !self.challenge
            && self.shed == 0
            && !self.hold
            && self.off.is_empty()
            && !self.publishing_paused
    }

    pub fn path(site: &Path) -> PathBuf {
        key::state_dir(site).join("control.json")
    }

    pub fn load(site: &Path) -> Saved {
        std::fs::read(Self::path(site))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn store(&self, site: &Path) -> Result<()> {
        key::engine_dir(site)?;
        let p = Self::path(site);
        let tmp = p.with_extension("json.tmp");
        {
            let mut f = key::owner_only(&tmp, false)?;
            f.write_all(&serde_json::to_vec_pretty(self)?)?;
        }
        std::fs::rename(&tmp, &p)?;
        Ok(())
    }

    /// One line per lever not at rest, for messages.
    pub fn summary(&self) -> Vec<String> {
        let mut v = Vec::new();
        if self.mode != Mode::Normal {
            v.push(format!("mode {}", self.mode.name()));
        }
        for b in &self.blocks {
            v.push(format!("blocked {b}"));
        }
        if self.rate > 0 {
            v.push(format!("{} request(s) a second per address", self.rate));
        }
        if self.challenge {
            v.push("\"under attack\" check on".into());
        }
        if self.shed > 0 {
            v.push(format!("shedding level at least {}", self.shed));
        }
        if self.hold {
            v.push("hold on".into());
        }
        for (c, r) in &self.off {
            v.push(format!("{c} off ({r})"));
        }
        if self.publishing_paused {
            v.push("publishing paused".into());
        }
        v
    }

    /// Apply `l` to the saved state alone (no server running).
    pub fn apply(&mut self, l: &Lever) -> Result<String, String> {
        match l {
            Lever::SwitchOff {
                compartment,
                reason,
            } => {
                self.off.insert(compartment.clone(), reason.clone());
            }
            Lever::BringBack { compartment } => {
                self.off.remove(compartment);
            }
            Lever::Mode { mode } => self.mode = *mode,
            Lever::Shed { level } => self.shed = *level,
            Lever::Pause { what } => match what {
                Pausable::Publishing => self.publishing_paused = true,
                w => {
                    for c in w.compartments() {
                        self.off.insert(c.name().into(), "paused".into());
                    }
                }
            },
            Lever::Resume { what } => match what {
                Pausable::Publishing => self.publishing_paused = false,
                w => {
                    for c in w.compartments() {
                        self.off.remove(c.name());
                    }
                }
            },
            Lever::RateLimit { per_second } => self.rate = *per_second,
            Lever::Block { net } => {
                let n = Net::parse(net)?;
                if !self.blocks.contains(&n) {
                    self.blocks.push(n);
                }
            }
            Lever::Unblock { net } => {
                let n = Net::parse(net)?;
                self.blocks.retain(|b| *b != n);
            }
            Lever::Challenge { on } => self.challenge = *on,
            Lever::Hold { on } => self.hold = *on,
            other => {
                return Err(format!(
                    "`{}` needs a running server (engine serve)",
                    other.describe()
                ));
            }
        }
        Ok(format!("{}: saved", l.describe()))
    }
}

/// One second of the graphs.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Sample {
    pub t: u64,
    pub rps: f64,
    pub eps: f64,
    pub avg_ms: f64,
    pub max_ms: f64,
    pub shed: u8,
    pub db_in_use: u32,
}

/// The job queue's counts, as last read.
#[derive(Debug, Clone, Default, Serialize)]
pub struct JobCounts {
    pub queued: i64,
    pub running: i64,
    pub dead: i64,
    pub at_unix: u64,
}

/// A lever waiting for a second operator.
#[derive(Debug, Clone, Serialize)]
pub struct Approval {
    pub id: String,
    pub lever: Lever,
    pub what: String,
    pub asked_by: String,
    #[serde(skip)]
    asked_user: Option<i64>,
    pub at_unix: u64,
}

/// Who pulls a lever.
#[derive(Debug, Clone)]
pub struct By {
    pub op: Operator,
    pub request_id: Option<String>,
}

/// What a lever would do.
#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub lever: String,
    pub effect: String,
    pub reverse: Option<String>,
    pub warnings: Vec<String>,
    pub dangerous: bool,
    pub available: bool,
}

/// What wire passes to [`ControlRoom::new`].
pub struct Parts {
    pub site: PathBuf,
    pub site_name: String,
    pub public_url: String,
    pub cfg: Option<toml::Table>,
    pub reg: Arc<Registry>,
    pub pools: Pools,
    pub secure_cookie: bool,
    pub behind_proxy: bool,
    #[cfg(feature = "auth")]
    pub auth_cfg: engine_auth::AuthConfig,
    #[cfg(feature = "publish")]
    pub publisher: Option<Arc<engine_publish::Publisher>>,
    pub cdn: engine_core::cdn::CdnConfig,
    /// The server's feature flags (the same cache run-time code reads).
    pub flags: engine_lifecycle::flags::Flags,
}

/// The control room of one server.
pub struct ControlRoom {
    pub(crate) site: PathBuf,
    pub(crate) site_name: String,
    pub(crate) public_url: String,
    pub(crate) cfg: ControlConfig,
    pub(crate) reg: Arc<Registry>,
    pub(crate) gate: Arc<Gate>,
    pools: Pools,
    pub(crate) flags: engine_lifecycle::flags::Flags,
    reserved: OnceLock<Pools>,
    #[cfg(feature = "auth")]
    auth_cfg: engine_auth::AuthConfig,
    #[cfg(feature = "auth")]
    auth: OnceLock<engine_auth::Auth>,
    key: RwLock<HostKey>,
    samples: Mutex<VecDeque<Sample>>,
    last_counts: Mutex<Option<(Instant, Counts)>>,
    jobs: Mutex<Option<JobCounts>>,
    approvals: Mutex<Vec<Approval>>,
    saved: Mutex<Saved>,
    #[cfg(feature = "publish")]
    publisher: Option<Arc<engine_publish::Publisher>>,
    cdn: engine_core::cdn::CdnConfig,
    #[cfg(feature = "jobs")]
    purger: Mutex<Option<Arc<dyn engine_cdn::CdnPurger>>>,
    #[cfg(feature = "jobs")]
    last_purge: tokio::sync::Mutex<Option<Instant>>,
    spool_lock: Mutex<()>,
    /// Sharing with other sites (D055), and the runtime its queries and
    /// saves run on: the site's own, not the control room's thread.
    share: OnceLock<(engine_admin::sharing::Sharing, tokio::runtime::Handle)>,
}

impl std::fmt::Debug for ControlRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlRoom")
            .field("site", &self.site)
            .finish_non_exhaustive()
    }
}

impl ControlRoom {
    /// The control room for a server: its credential loaded (made the
    /// first time), the levers an operator left set put back.
    pub fn new(p: Parts) -> Result<Arc<ControlRoom>> {
        let cfg = ControlConfig::from_site(p.cfg.as_ref())?;
        key::adopt_state(&p.site)
            .context("moving the control room's files to the host's folder")?;
        let key = HostKey::load_or_create(&p.site)?;
        let proxies = match &cfg.trusted_proxies {
            Some(v) => v
                .iter()
                .map(|a| {
                    Net::parse(a).map_err(|e| anyhow::anyhow!("[control] trusted_proxies: {e}"))
                })
                .collect::<Result<Vec<_>>>()?,
            None if p.behind_proxy => vec![
                Net::parse("127.0.0.0/8").expect("a network"),
                Net::parse("::1").expect("an address"),
            ],
            None => Vec::new(),
        };
        let trust = engine_core::control::Trust {
            proxies,
            hops: cfg.proxy_hops,
            ipv6_prefix: cfg.ipv6_prefix,
        };
        let gate = Gate::new(key.derive("pass"), p.secure_cookie, trust);
        let saved = Saved::load(&p.site);
        let c = Arc::new(ControlRoom {
            site: p.site,
            site_name: p.site_name.clone(),
            public_url: p.public_url,
            cfg,
            reg: p.reg,
            gate,
            pools: p.pools,
            flags: p.flags,
            reserved: OnceLock::new(),
            #[cfg(feature = "auth")]
            auth_cfg: p.auth_cfg,
            #[cfg(feature = "auth")]
            auth: OnceLock::new(),
            key: RwLock::new(key),
            samples: Mutex::new(VecDeque::with_capacity(SAMPLES)),
            last_counts: Mutex::default(),
            jobs: Mutex::default(),
            approvals: Mutex::default(),
            saved: Mutex::new(saved),
            #[cfg(feature = "publish")]
            publisher: p.publisher,
            cdn: p.cdn,
            #[cfg(feature = "jobs")]
            purger: Mutex::default(),
            #[cfg(feature = "jobs")]
            last_purge: tokio::sync::Mutex::default(),
            share: OnceLock::new(),
            spool_lock: Mutex::default(),
        });
        Ok(c)
    }

    /// Put the saved levers back (a restart keeps the operators' changes).
    /// Called once every compartment is wired (a switch-off needs its
    /// compartment present).
    pub(crate) fn restore(&self) {
        let s = lock(&self.saved).clone();
        if s.is_default() {
            return;
        }
        self.gate.set_mode(s.mode);
        self.gate.set_blocks(s.blocks.clone());
        self.gate.set_rate(s.rate);
        self.gate.set_challenge(s.challenge);
        self.reg.set_shed_floor(s.shed);
        self.reg.set_hold(s.hold);
        for (name, reason) in &s.off {
            if let Some(c) = Compartment::from_name(name)
                && self.reg.present(c)
            {
                self.reg.switch_off(c, reason.clone());
            }
        }
        #[cfg(feature = "publish")]
        if let Some(p) = &self.publisher {
            p.set_paused(s.publishing_paused);
        }
        eprintln!(
            "control room: levers an operator set are still set ({}); `engine control status` \
             lists them",
            s.summary().join("; ")
        );
    }

    /// The gate on the public listener.
    pub fn gate(&self) -> &Arc<Gate> {
        &self.gate
    }

    pub fn config(&self) -> &ControlConfig {
        &self.cfg
    }

    /// The pool held for the control room (made on first use, in the
    /// runtime that uses it first: the control room's own thread under
    /// `engine serve`).
    pub fn reserved(&self) -> &Db {
        &self.reserved_pools().site
    }

    /// Of each of the site's databases.
    fn reserved_pools(&self) -> &Pools {
        self.reserved
            .get_or_init(|| self.pools.reserved(self.cfg.reserved_connections))
    }

    /// Accounts on the reserved pool (operator sign-in and re-checks).
    #[cfg(feature = "auth")]
    pub fn auth(&self) -> &engine_auth::Auth {
        self.auth.get_or_init(|| {
            engine_auth::Auth::new(
                self.reserved_pools().clone(),
                self.auth_cfg.clone(),
                &self.site_name,
                &self.public_url,
                Arc::new(engine_auth::LogNotifier),
            )
        })
    }

    /// Use this purger for the CDN lever (tests: a recording purger).
    #[cfg(feature = "jobs")]
    pub fn set_purger(&self, p: Arc<dyn engine_cdn::CdnPurger>) {
        *lock(&self.purger) = Some(p);
    }

    pub(crate) fn key(&self) -> HostKey {
        self.key.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    // ----- levers -------------------------------------------------------------

    /// What `l` would do now.
    pub fn preview(&self, l: &Lever, operator_ip: Option<IpAddr>) -> Preview {
        let mut warnings = Vec::new();
        let mut available = true;
        let effect = match l {
            Lever::SwitchOff { compartment, .. } => {
                format!(
                    "{compartment} answers \"temporarily unavailable\" (its jobs wait) until it \
                     is brought back. Nothing brings it back on its own."
                )
            }
            Lever::BringBack { compartment } => format!(
                "{compartment} is switched on, its breaker closed, or tried at once if it could \
                 not start."
            ),
            Lever::Mode {
                mode: Mode::FilesOnly,
            } => {
                let n = self
                    .reg
                    .snapshot()
                    .iter()
                    .filter(|s| s.compartment != Compartment::Health)
                    .count();
                format!(
                    "Only published files, the control room and health are answered: {n} \
                     feature(s) stop answering, forms and sign-in included. Pages that are not \
                     published get 404."
                )
            }
            Lever::Mode {
                mode: Mode::ReadOnly,
            } => "Requests that change something (form \
                posts, saves, sign-ins) are refused with 503; reading works."
                .into(),
            Lever::Mode { mode: Mode::Normal } => "Everything is answered again.".into(),
            Lever::Shed { level } => format!(
                "The shedding level is at least {level}: {}.",
                match level {
                    0 => "the monitor alone decides",
                    1 => "background jobs wait",
                    2 => "jobs wait and editing is refused",
                    3 => "jobs, editing and pages rendered per request are refused",
                    _ => "everything but published files, health and the control room is refused",
                }
            ),
            Lever::Pause { what } => match what {
                Pausable::Jobs => "Background jobs, mail and webhooks wait in the queue.".into(),
                Pausable::Publishing => {
                    "Changes wait in the change log; nothing is published until resumed.".into()
                }
                Pausable::Editing => "The admin refuses edits (the control room stays).".into(),
            },
            Lever::Resume { what } => format!("{} start again.", what.name()),
            Lever::RateLimit { per_second: 0 } => "No limit per address.".into(),
            Lever::RateLimit { per_second } => format!(
                "Each address gets at most {per_second} request(s) a second (bursts of twice \
                 that); more get 429."
            ),
            Lever::Block { net } => match Net::parse(net) {
                Ok(n) => {
                    if let Some(ip) = operator_ip
                        && n.contains(ip)
                    {
                        warnings.push(format!(
                            "Your own address ({ip}) is in {n}: you would lose the public \
                             listener (the control room and `engine control` still work)."
                        ));
                    }
                    format!(
                        "Every request from {n} ({} address(es)) gets 403, published files \
                         included.",
                        n.size()
                    )
                }
                Err(e) => {
                    available = false;
                    e
                }
            },
            Lever::Unblock { net } => format!("{net} is let in again."),
            Lever::Challenge { on: true } => "Every visitor first gets a short check page that \
                sets a cookie; clients without cookies get no further."
                .into(),
            Lever::Challenge { on: false } => "No check page.".into(),
            Lever::Hold { on: true } => "Nothing comes back on its own: degraded compartments \
                get no trial and failed starts are not retried until an operator brings them \
                back or releases the hold."
                .into(),
            Lever::Hold { on: false } => "Automatic recovery runs again.".into(),
            Lever::RevokeAll => {
                if self.cfg.two_person {
                    warnings.push("A second operator must approve.".into());
                }
                "Every account is signed out everywhere, every API token is revoked and every \
                 other control room session ends. It cannot be undone."
                    .into()
            }
            Lever::RotateSecrets => "New host credential (outstanding break-glass links stop \
                working) and a new key for the \"under attack\" passes (visitors are checked \
                again). Secrets from the environment (ENGINE_SECRET_KEY, the database password) \
                are not the engine's to rotate."
                .into(),
            Lever::Rollback => {
                available = false;
                ROLLBACK_DEFERRED.into()
            }
            Lever::PurgeCdn => {
                #[cfg(feature = "jobs")]
                let set = lock(&self.purger).is_some();
                #[cfg(not(feature = "jobs"))]
                let set = false;
                if !set
                    && (!self.cdn.enabled || self.cdn.purge == engine_core::cdn::PurgeKind::None)
                {
                    available = false;
                    "No CDN purge is set up ([cache.cdn] purge).".into()
                } else {
                    "Every copy the CDN holds is purged; it fetches each page again.".into()
                }
            }
        };
        if let Err(e) = l.validate() {
            available = false;
            warnings.push(e);
        }
        Preview {
            lever: l.describe(),
            effect,
            reverse: l.reverse().map(|r| r.describe()),
            warnings,
            dangerous: !l.restores(),
            available,
        }
    }

    /// Ask for `l`: applied now, or (two-person rule) left for a second
    /// operator. Every outcome is audited.
    pub async fn request(&self, by: &By, l: &Lever) -> Result<String, String> {
        l.validate()?;
        if self.cfg.two_person && l.two_person() {
            let a = Approval {
                id: key::random_hex(6),
                lever: l.clone(),
                what: l.describe(),
                asked_by: by.op.name.clone(),
                asked_user: by.op.user_id,
                at_unix: key::now_unix(),
            };
            let id = a.id.clone();
            lock(&self.approvals).push(a);
            let mut ch = Map::new();
            ch.insert("lever".into(), json!(l));
            ch.insert("approval".into(), json!(id));
            self.record(
                &actor_of(by),
                &format!("request_{}", l.action()),
                "approval",
                &id,
                ch,
                Some(&l.describe()),
            )
            .await;
            return Ok(format!(
                "Waiting for a second operator to approve: {} (request {id}).",
                l.describe()
            ));
        }
        self.apply(by, l, None).await
    }

    /// A second operator approves a waiting lever.
    pub async fn approve(&self, by: &By, id: &str) -> Result<String, String> {
        let a = {
            let mut v = lock(&self.approvals);
            v.retain(|a| key::now_unix().saturating_sub(a.at_unix) < 3600);
            let Some(i) = v.iter().position(|a| a.id == id) else {
                return Err("No such request (requests expire after an hour).".into());
            };
            let a = &v[i];
            let same = a.asked_by == by.op.name
                || (a.asked_user.is_some() && a.asked_user == by.op.user_id);
            if same {
                return Err("A second operator must approve: not the one who asked.".into());
            }
            v.remove(i)
        };
        let note = format!("asked by {}, approved by {}", a.asked_by, by.op.name);
        self.apply(by, &a.lever, Some(&note)).await
    }

    pub fn approvals(&self) -> Vec<Approval> {
        lock(&self.approvals).clone()
    }

    /// Pull `l` now, and audit it.
    pub async fn apply(&self, by: &By, l: &Lever, note: Option<&str>) -> Result<String, String> {
        let t0 = Instant::now();
        let r = self.pull(by, l).await;
        let pulled = t0.elapsed();
        let mut ch = Map::new();
        ch.insert("lever".into(), json!(l));
        match &r {
            Ok(m) => ch.insert("result".into(), json!(m)),
            Err(e) => ch.insert("refused".into(), json!(e)),
        };
        let (ty, id) = l.object();
        let note = match note {
            Some(n) => format!("{}; {n}", l.describe()),
            None => l.describe(),
        };
        self.record(&actor_of(by), &l.action(), ty, &id, ch, Some(&note))
            .await;
        if r.is_ok() {
            self.save(l);
        }
        if t0.elapsed() > Duration::from_millis(500) {
            eprintln!(
                "control room: `{}` took {:.2} s ({:.2} s to pull it)",
                l.action(),
                t0.elapsed().as_secs_f64(),
                pulled.as_secs_f64()
            );
        }
        r
    }

    fn save(&self, l: &Lever) {
        let mut s = lock(&self.saved);
        // Levers with no state (revoke, rotate...) leave it as it is.
        let _ = s.apply(l);
        #[cfg(feature = "publish")]
        if let Some(p) = &self.publisher {
            s.publishing_paused = p.paused();
        }
        if let Err(e) = s.store(&self.site) {
            eprintln!("control room: saving the levers: {e:#}");
        }
    }

    async fn pull(&self, by: &By, l: &Lever) -> Result<String, String> {
        let who = &by.op.name;
        match l {
            Lever::SwitchOff {
                compartment,
                reason,
            } => {
                let c = levers::compartment_named(compartment)?;
                if !self.reg.present(c) {
                    return Err(format!("{c} is not in this server"));
                }
                let why = if reason.is_empty() {
                    format!("switched off by {who}")
                } else {
                    format!("switched off by {who}: {reason}")
                };
                self.reg.switch_off(c, why);
                Ok(format!("{c} is off."))
            }
            Lever::BringBack { compartment } => {
                let c = levers::compartment_named(compartment)?;
                if !self.reg.present(c) {
                    return Err(format!("{c} is not in this server"));
                }
                if self.reg.bring_back(c, format!("brought back by {who}")) {
                    Ok(format!("{c} is back (or being started)."))
                } else {
                    Ok(format!("{c} was up."))
                }
            }
            Lever::Mode { mode } => {
                self.gate.set_mode(*mode);
                Ok(format!("Mode: {}.", mode.name()))
            }
            Lever::Shed { level } => {
                self.reg.set_shed_floor(*level);
                Ok(format!("Shedding level at least {level}."))
            }
            Lever::Pause { what } | Lever::Resume { what } => {
                let on = matches!(l, Lever::Pause { .. });
                if *what == Pausable::Publishing {
                    #[cfg(feature = "publish")]
                    if let Some(p) = &self.publisher {
                        p.set_paused(on);
                        // A follower has nothing to catch up: the leader
                        // publishes (its own pause is its own lever).
                        if !on && p.is_leader() {
                            let p = p.clone();
                            tokio::task::spawn_blocking(move || {
                                if let Err(e) = p.process_pending() {
                                    eprintln!("publish after resume: {e:#}");
                                }
                            });
                        }
                        return Ok(format!(
                            "Publishing {}.",
                            if on { "paused" } else { "resumed" }
                        ));
                    }
                    return Err("This server does not publish.".into());
                }
                let present: Vec<Compartment> = what
                    .compartments()
                    .iter()
                    .copied()
                    .filter(|c| self.reg.present(*c))
                    .collect();
                if present.is_empty() {
                    return Err(format!("This server has no {}.", what.name()));
                }
                for c in &present {
                    if on {
                        self.reg.switch_off(*c, format!("paused by {who}"));
                    } else {
                        self.reg.bring_back(*c, format!("resumed by {who}"));
                    }
                }
                Ok(format!(
                    "{} {}.",
                    what.name(),
                    if on { "paused" } else { "resumed" }
                ))
            }
            Lever::RateLimit { per_second } => {
                self.gate.set_rate(*per_second);
                Ok(l.describe())
            }
            Lever::Block { net } => {
                let n = Net::parse(net)?;
                let mut b = self.gate.blocks();
                if !b.contains(&n) {
                    if b.len() >= engine_core::control::MAX_BLOCKS {
                        return Err("Too many blocks: remove some first.".into());
                    }
                    b.push(n);
                }
                self.gate.set_blocks(b);
                Ok(format!("{n} is blocked."))
            }
            Lever::Unblock { net } => {
                let n = Net::parse(net)?;
                let mut b = self.gate.blocks();
                b.retain(|x| *x != n);
                self.gate.set_blocks(b);
                Ok(format!("{n} is let in."))
            }
            Lever::Challenge { on } => {
                self.gate.set_challenge(*on);
                Ok(l.describe())
            }
            Lever::Hold { on } => {
                self.reg.set_hold(*on);
                Ok(l.describe())
            }
            Lever::RevokeAll => self.revoke_all().await,
            Lever::RotateSecrets => {
                let k = HostKey::write_new(&self.site).map_err(|e| format!("{e:#}"))?;
                self.gate.set_key(k.derive("pass"));
                *self.key.write().unwrap_or_else(|p| p.into_inner()) = k;
                Ok(
                    "Rotated: the host credential (control.key) and the \"under attack\" \
                    pass key."
                        .into(),
                )
            }
            Lever::Rollback => Err(ROLLBACK_DEFERRED.into()),
            Lever::PurgeCdn => self.purge_cdn().await,
        }
    }

    async fn revoke_all(&self) -> Result<String, String> {
        #[cfg(feature = "auth")]
        {
            let n = self
                .auth()
                .end_every_session()
                .await
                .map_err(|e| format!("signing everyone out failed (database: {e:#})"))?;
            #[allow(unused_mut)]
            let mut msg = format!("{n} session(s) ended");
            #[cfg(feature = "roles")]
            {
                let t = self
                    .auth()
                    .revoke_every_scim_token()
                    .await
                    .map_err(|e| format!("{msg}; revoking SCIM tokens failed: {e:#}"))?;
                msg.push_str(&format!(", {t} SCIM token(s) revoked"));
            }
            #[cfg(feature = "api")]
            {
                let t = engine_api::TokenStore::new(self.reserved_pools().users().clone())
                    .revoke_all()
                    .await
                    .map_err(|e| format!("{msg}; revoking API tokens failed: {e:#}"))?;
                msg.push_str(&format!(", {t} API token(s) revoked"));
            }
            #[cfg(feature = "oauth")]
            {
                let t = engine_api::oauth::revoke_all(self.reserved_pools().users())
                    .await
                    .map_err(|e| format!("{msg}; ending apps' access failed: {e:#}"))?;
                msg.push_str(&format!(", {t} app grant(s) revoked"));
            }
            Ok(format!("{msg}."))
        }
        #[cfg(not(feature = "auth"))]
        {
            Ok("No accounts in this build: nothing to sign out.".into())
        }
    }

    async fn purge_cdn(&self) -> Result<String, String> {
        #[cfg(feature = "jobs")]
        {
            let purger = match lock(&self.purger).clone() {
                Some(p) => Some(p),
                None => engine_cdn::from_config(&self.cdn).map_err(|e| format!("{e:#}"))?,
            };
            let Some(p) = purger else {
                return Err("No CDN purge is set up ([cache.cdn] purge).".into());
            };
            let all = format!("{}{}", self.cdn.key_prefix, engine_core::cdn::ALL);
            engine_cdn::purge_in_batches(&*p, &self.last_purge, vec![all.clone()], Some(&all))
                .await
                .map_err(|e| format!("the CDN refused the purge: {e:#}"))?;
            Ok(format!("Purged everything at the CDN ({}).", p.name()))
        }
        #[cfg(not(feature = "jobs"))]
        {
            Err("CDN purges need the `jobs` feature.".into())
        }
    }

    // ----- the flight recorder --------------------------------------------------

    /// Record an operator's action: in the audit log, or (database
    /// unavailable) in the host's local log, replayed later.
    pub async fn record(
        &self,
        actor: &Actor,
        action: &str,
        object_type: &str,
        object_id: &str,
        changes: Map<String, Json>,
        note: Option<&str>,
    ) {
        if !self.pools.site.health().is_down() {
            let t0 = Instant::now();
            let r = tokio::time::timeout(
                Duration::from_secs(3),
                engine_lifecycle::audit::record_operator(
                    self.reserved(),
                    actor,
                    action,
                    object_type,
                    object_id,
                    changes.clone(),
                    note,
                    None,
                ),
            )
            .await;
            if t0.elapsed() > Duration::from_millis(500) {
                eprintln!(
                    "control room: writing `{action}` to the audit log took {:.2} s",
                    t0.elapsed().as_secs_f64()
                );
            }
            match r {
                Ok(Ok(())) => return,
                Ok(Err(e)) => eprintln!("control room: audit log: {e:#} (kept on the host)"),
                Err(_) => eprintln!("control room: audit log timed out (kept on the host)"),
            }
        }
        let line = Spooled {
            at_unix: key::now_unix(),
            actor: actor.name.clone(),
            request_id: actor.request_id.clone(),
            action: action.into(),
            object_type: object_type.into(),
            object_id: object_id.into(),
            changes,
            note: note.map(str::to_string),
        };
        let _g = lock(&self.spool_lock);
        if let Err(e) = spool(&self.site, &line) {
            eprintln!("error: control room: could not record `{action}` anywhere: {e:#}");
        }
    }

    /// Write what the host's local log holds into the audit log (the
    /// database answers again). Returns how many entries.
    pub async fn replay(&self) -> Result<usize> {
        if self.pools.site.health().is_down() {
            return Ok(0);
        }
        let p = spool_path(&self.site);
        let work = p.with_extension("jsonl.replaying");
        {
            let _g = lock(&self.spool_lock);
            if !work.exists() {
                if !p.exists() {
                    return Ok(0);
                }
                std::fs::rename(&p, &work)?;
            }
        }
        let text = std::fs::read_to_string(&work)?;
        let mut n = 0;
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let Ok(s) = serde_json::from_str::<Spooled>(line) else {
                eprintln!("control room: skipping a damaged line of the local audit log");
                continue;
            };
            let actor = Actor::new(ActorKind::Operator, s.actor.clone());
            let actor = match s.request_id {
                Some(r) => actor.with_request(r),
                None => actor,
            };
            let note = format!(
                "{} (recorded on the host while the database was unavailable)",
                s.note.as_deref().unwrap_or("")
            );
            engine_lifecycle::audit::record_operator(
                self.reserved(),
                &actor,
                &s.action,
                &s.object_type,
                &s.object_id,
                s.changes,
                Some(note.trim_start()),
                engine_db::Timestamp::from_unix(s.at_unix as i64),
            )
            .await?;
            n += 1;
        }
        std::fs::remove_file(&work)?;
        Ok(n)
    }

    // ----- readings ---------------------------------------------------------------

    /// Take one sample for the graphs (once a second).
    pub fn sample(&self) {
        let now = Instant::now();
        let c = self.gate.stats.take();
        let mut last = lock(&self.last_counts);
        if let Some((t0, c0)) = *last {
            let dt = now.duration_since(t0).as_secs_f64().max(0.001);
            let dreq = c.requests.saturating_sub(c0.requests);
            let s = Sample {
                t: key::now_unix(),
                rps: dreq as f64 / dt,
                eps: c.errors.saturating_sub(c0.errors) as f64 / dt,
                avg_ms: if dreq == 0 {
                    0.0
                } else {
                    c.latency_us.saturating_sub(c0.latency_us) as f64 / dreq as f64 / 1000.0
                },
                max_ms: c.latency_max_us as f64 / 1000.0,
                shed: self.reg.shed_level(),
                db_in_use: self.pools.site.connections().1,
            };
            let mut v = lock(&self.samples);
            if v.len() >= SAMPLES {
                v.pop_front();
            }
            v.push_back(s);
        }
        *last = Some((now, c));
    }

    /// Read the job queue's counts (every few seconds, on the reserved
    /// pool; the last counts stay shown while the database is down).
    pub async fn read_jobs(&self) {
        #[cfg(feature = "jobs")]
        {
            if self.pools.site.health().is_down() || !self.reg.present(Compartment::Jobs) {
                return;
            }
            let r = tokio::time::timeout(
                Duration::from_secs(2),
                engine_jobs::Jobs::new(self.reserved().clone()).counts(),
            )
            .await;
            if let Ok(Ok(rows)) = r {
                let get = |k: &str| rows.iter().find(|(s, _)| s == k).map_or(0, |(_, n)| *n);
                *lock(&self.jobs) = Some(JobCounts {
                    queued: get("queued"),
                    running: get("running"),
                    dead: get("dead"),
                    at_unix: key::now_unix(),
                });
            }
        }
    }

    pub fn samples(&self) -> Vec<Sample> {
        lock(&self.samples).iter().copied().collect()
    }

    /// Every reading, structured.
    pub fn readings(&self) -> Readings {
        let st = self.pools.site.health().status();
        let (open, in_use) = self.pools.site.connections();
        let shares = self
            .reg
            .snapshot()
            .iter()
            .map(|s| ShareReading {
                name: s.name,
                available: self.pools.site.share_available(s.compartment),
                share: s.pool_share,
            })
            .collect();
        let r = engine_core::resources::get();
        #[cfg(feature = "publish")]
        let publishing = self.publisher.as_ref().map(|p| p.paused());
        #[cfg(not(feature = "publish"))]
        let publishing: Option<bool> = None;
        Readings {
            at_unix: key::now_unix(),
            compartments: self.reg.snapshot(),
            hold: self.reg.held(),
            shedding: self.reg.pressure(),
            db: DbReading {
                up: st.up,
                asleep: st.asleep,
                down_for_s: st.down_for.map(|d| d.as_secs_f64()),
                max: self.pools.site.max_connections(),
                open,
                in_use,
                reserved: self.cfg.reserved_connections,
                shares,
            },
            memory: MemReading {
                resident: engine_core::control::resident_memory(),
                total: r.memory,
            },
            disk: engine_core::control::disk_space(&self.site)
                .map(|(free, total)| DiskReading { free, total }),
            jobs: lock(&self.jobs).clone(),
            gate: GateReading {
                mode: self.gate.mode(),
                blocks: self.gate.blocks().iter().map(ToString::to_string).collect(),
                rate: self.gate.rate(),
                challenge: self.gate.challenge(),
                counts: self.gate.stats.peek(),
            },
            publishing_paused: publishing,
            approvals: self.approvals(),
            two_person: self.cfg.two_person,
            last: lock(&self.samples).back().copied(),
        }
    }

    /// The readings for the health endpoint's detail.
    pub fn health(&self) -> Json {
        let g = &self.gate;
        json!({
            "mode": g.mode().name(),
            "blocks": g.blocks().len(),
            "rate_per_address": g.rate(),
            "challenge": g.challenge(),
            "hold": self.reg.held(),
            "audit_waiting_on_host": spool_path(&self.site).exists(),
        })
    }

    /// Run the control room's own thread: its runtime drives the reserved
    /// pool, the control socket, the sampler and the replay of the host's
    /// log. It is not one of the site's runtime threads, so a flood that
    /// keeps those busy does not starve it.
    pub fn spawn(self: &Arc<Self>) -> Result<()> {
        let me = self.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name("control-room".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = tx.send(Err(format!("control room runtime: {e}")));
                        return;
                    }
                };
                rt.block_on(me.run(tx));
            })
            .context("starting the control room's thread")?;
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => anyhow::bail!(e),
            Err(_) => anyhow::bail!("the control room did not start"),
        }
    }

    async fn run(self: Arc<Self>, ready: std::sync::mpsc::Sender<Result<(), String>>) {
        // The reserved pool belongs to this runtime.
        let _ = self.reserved();
        match socket::serve(self.clone()) {
            Ok(path) => println!("Control socket: {} (engine control)", path.display()),
            Err(e) => eprintln!("warning: control room: no control socket: {e:#}"),
        }
        let _ = ready.send(Ok(()));
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            self.sample();
            if n.is_multiple_of(5) {
                self.read_jobs().await;
            }
            if n.is_multiple_of(10) {
                match self.replay().await {
                    Ok(0) => {}
                    Ok(k) => println!(
                        "control room: {k} entr(ies) of the host's local audit log written to \
                         the audit log"
                    ),
                    Err(e) => eprintln!("control room: replaying the host's audit log: {e:#}"),
                }
            }
            n += 1;
        }
    }
}

fn actor_of(by: &By) -> Actor {
    let a = by.op.actor();
    match &by.request_id {
        Some(r) => a.with_request(r.clone()),
        None => a,
    }
}

const ROLLBACK_DEFERRED: &str = "Not available yet: the engine keeps no previous release or \
    previous publish to go back to (`engine build` replaces the output, the publisher rewrites \
    pages in place). Content has revisions (restore one in the admin). Releases and backups \
    to roll back to come with Ingotyard's releases and v1.1's backups.";

/// An error-level line (and the health reading counts it): the only
/// alerting the engine has yet.
pub fn alert(msg: &str) {
    eprintln!("error: ALERT: control room: {msg}");
}

/// An audit entry waiting on the host.
#[derive(Debug, Serialize, Deserialize)]
struct Spooled {
    at_unix: u64,
    actor: Option<String>,
    request_id: Option<String>,
    action: String,
    object_type: String,
    object_id: String,
    changes: Map<String, Json>,
    note: Option<String>,
}

pub fn spool_path(site: &Path) -> PathBuf {
    key::state_dir(site).join("control-audit.jsonl")
}

fn spool(site: &Path, s: &Spooled) -> Result<()> {
    key::engine_dir(site)?;
    let mut f = key::owner_only(&spool_path(site), true)?;
    let mut line = serde_json::to_vec(s)?;
    line.push(b'\n');
    f.write_all(&line)?;
    f.sync_data()?;
    Ok(())
}

/// Record a lever pulled from a shell with no server running (the server
/// replays it into the audit log when it runs and the database answers).
pub fn spool_from_shell(site: &Path, who: &str, l: &Lever, result: &str) -> Result<()> {
    let mut ch = Map::new();
    ch.insert("lever".into(), json!(l));
    ch.insert("result".into(), json!(result));
    let (ty, id) = l.object();
    spool(
        site,
        &Spooled {
            at_unix: key::now_unix(),
            actor: Some(format!("{who} (shell)")),
            request_id: None,
            action: l.action(),
            object_type: ty.into(),
            object_id: id,
            changes: ch,
            note: Some(format!("{} (no server was running)", l.describe())),
        },
    )
}

// ----- readings, structured ---------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Readings {
    pub at_unix: u64,
    pub compartments: Vec<Status>,
    pub hold: bool,
    pub shedding: Pressure,
    pub db: DbReading,
    pub memory: MemReading,
    pub disk: Option<DiskReading>,
    pub jobs: Option<JobCounts>,
    pub gate: GateReading,
    pub publishing_paused: Option<bool>,
    pub approvals: Vec<Approval>,
    pub two_person: bool,
    pub last: Option<Sample>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DbReading {
    pub up: bool,
    pub asleep: bool,
    pub down_for_s: Option<f64>,
    pub max: u32,
    pub open: u32,
    pub in_use: u32,
    pub reserved: u32,
    pub shares: Vec<ShareReading>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShareReading {
    pub name: &'static str,
    pub available: usize,
    pub share: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemReading {
    pub resident: Option<u64>,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskReading {
    pub free: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GateReading {
    pub mode: Mode,
    pub blocks: Vec<String>,
    pub rate: u32,
    pub challenge: bool,
    pub counts: Counts,
}

impl Readings {
    /// The readings as text (`engine control status`, screen readers).
    pub fn text(&self) -> String {
        let mut o = String::new();
        let mb = |b: u64| format!("{:.0} MiB", b as f64 / 1048576.0);
        o.push_str(&format!(
            "mode: {}\nshedding level: {} of 4 (set by hand: at least {})\nhold: {}\n",
            self.gate.mode.name(),
            self.shedding.level,
            self.shedding.floor,
            if self.hold { "on" } else { "off" }
        ));
        o.push_str(&format!(
            "database: {}, {} of {} connection(s) in use, {} reserved for the control room\n",
            if self.db.up { "up" } else { "down" },
            self.db.in_use,
            self.db.max,
            self.db.reserved
        ));
        if let Some(r) = self.memory.resident {
            o.push_str(&format!("memory: {} of {}\n", mb(r), mb(self.memory.total)));
        }
        if let Some(d) = &self.disk {
            o.push_str(&format!("disk: {} free of {}\n", mb(d.free), mb(d.total)));
        }
        if let Some(j) = &self.jobs {
            o.push_str(&format!(
                "jobs: {} queued, {} running, {} dead\n",
                j.queued, j.running, j.dead
            ));
        }
        if let Some(p) = self.publishing_paused {
            o.push_str(&format!(
                "publishing: {}\n",
                if p { "paused" } else { "running" }
            ));
        }
        if let Some(s) = &self.last {
            o.push_str(&format!(
                "requests: {:.0}/s, errors {:.1}/s, latency {:.1} ms average, {:.1} ms slowest\n",
                s.rps, s.eps, s.avg_ms, s.max_ms
            ));
        }
        o.push_str(&format!(
            "blocked: {}\nrate limit per address: {}\n\"under attack\" check: {}\n",
            if self.gate.blocks.is_empty() {
                "nothing".to_string()
            } else {
                self.gate.blocks.join(", ")
            },
            if self.gate.rate == 0 {
                "none".to_string()
            } else {
                format!("{}/s", self.gate.rate)
            },
            if self.gate.challenge { "on" } else { "off" }
        ));
        for s in &self.compartments {
            o.push_str(&format!("{}: {}", s.name, s.state.name()));
            if let Some(r) = &s.reason {
                o.push_str(&format!(" ({r})"));
            }
            o.push('\n');
        }
        for a in &self.approvals {
            o.push_str(&format!(
                "waiting for approval: {} (asked by {}, request {})\n",
                a.what, a.asked_by, a.id
            ));
        }
        o
    }
}
