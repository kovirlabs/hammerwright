//! Settings of the hosting admin, not of a site's owner (DECISIONS.md,
//! "Start on demand", "Sleeping Postgres watchdog"): whether the engine
//! exits when idle, and whether the site's PostgreSQL is put to sleep when
//! unused. They come from the environment the service runs with, or from
//! the host's file (`/etc/hammerwright/host.toml`, or `ENGINE_HOST_CONFIG`);
//! never from a site's `site.toml`, so a site cannot turn them on or off
//! for itself. Engine and database are switched separately.
//!
//! ```toml
//! [defaults]
//! engine_idle_exit_seconds = 0      # 0: never (the default)
//! db_sleep_seconds = 0              # 0: never (the default)
//! # {site} is replaced by ENGINE_SITE_ID
//! db_wake_command  = ["/usr/local/lib/hammerwright/hammerwright-db-hook", "wake",  "systemd:hammerwright-pg@{site}.service"]
//! db_sleep_command = ["/usr/local/lib/hammerwright/hammerwright-db-hook", "sleep", "systemd:hammerwright-pg@{site}.service"]
//! live_keeps_awake = false          # open live-region streams count as use
//!
//! [auth]
//! passwords = "allow"               # or "forbid": no site on this host
//!                                   # may turn passwords + TOTP on (D012)
//!
//! [sites.blog]                      # by ENGINE_SITE_ID
//! engine_idle_exit_seconds = 300
//! db_sleep_seconds = 600
//!
//! [reserve]                         # kept from the sites, for the OS and
//! memory = "1G"                     # the control room; each key wins over
//! cpu = 0.5                         # the default computed from the machine
//! tasks = 4096
//! storage = "10G"                   # disk space site writes can't use
//! site_memory_percent = 75          # one site's share of the sites' memory
//!
//! [supervisor]                      # `engine host supervise` (D011); each
//! protect_percent = 50              # key wins over its default
//! cpu_weight = 100
//! io_weight = 100
//! pressure_high = 10.0              # PSI "some avg10", percent
//! pressure_low = 2.0
//! quiet_seconds = 30
//! interval_seconds = 2
//! ```
//!
//! `ENGINE_IDLE_EXIT_SECONDS` in the environment wins over the file. A
//! `db_sleep_seconds` in `[defaults]` does not apply to an engine of the
//! `app` preset (web apps keep their database running): such a site sleeps
//! only with a `[sites.<id>]` entry of its own.
//!
//! Open live-region streams (server-sent events, the `realtime` feature)
//! do not keep the engine or its database awake past the quiet period
//! unless `live_keeps_awake = true` (DECISIONS.md, "Real-time").

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

/// Seconds of quiet before the engine exits (overrides the file).
pub const IDLE_EXIT_ENV: &str = "ENGINE_IDLE_EXIT_SECONDS";
/// The host file's path (default `/etc/hammerwright/host.toml`).
pub const HOST_CONFIG_ENV: &str = "ENGINE_HOST_CONFIG";
/// This site's name in the host file (the systemd instance name).
pub const SITE_ID_ENV: &str = "ENGINE_SITE_ID";

/// Where the host keeps each site's control-room state, one folder per
/// site: outside the sites' folders, so a full or locked site filesystem
/// never stops the control room from recording (DECISIONS.md, "The storage
/// floor").
pub const CONTROL_STATE_ENV: &str = "ENGINE_CONTROL_STATE";
const DEFAULT_CONTROL_STATE: &str = "/var/lib/hammerwright/sites";

/// `ENGINE_CONTROL_STATE`, or `/var/lib/hammerwright/sites`.
pub fn control_state_root() -> PathBuf {
    std::env::var_os(CONTROL_STATE_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(|| DEFAULT_CONTROL_STATE.into(), PathBuf::from)
}

const DEFAULT_PATH: &str = "/etc/hammerwright/host.toml";

/// A wake that has not made the database reachable after this long failed
/// (unless `db_wake_timeout_seconds` says otherwise).
pub const DEFAULT_WAKE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostFile {
    #[serde(default)]
    defaults: Level,
    #[serde(default)]
    auth: HostAuth,
    #[serde(default)]
    reserve: ReserveConfig,
    /// The PSI supervisor's settings ([`crate::supervisor`]).
    #[serde(default)]
    pub(crate) supervisor: crate::supervisor::SupervisorConfig,
    #[serde(default)]
    sites: std::collections::BTreeMap<String, Level>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Level {
    engine_idle_exit_seconds: Option<u64>,
    db_sleep_seconds: Option<u64>,
    db_wake_command: Option<Vec<String>>,
    db_sleep_command: Option<Vec<String>>,
    db_wake_timeout_seconds: Option<u64>,
    live_keeps_awake: Option<bool>,
}

/// `[auth]`: sign-in limits every site on the host keeps (D012).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostAuth {
    #[serde(default)]
    passwords: HostPasswords,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum HostPasswords {
    /// Each site decides (off by default, D012).
    #[default]
    Allow,
    /// No site may turn passwords + TOTP on: a site is never looser than
    /// its host.
    Forbid,
}

/// Whether the hosting admin forbids passwords (and TOTP) for every site
/// (`[auth] passwords = "forbid"` in the host file).
pub fn passwords_forbidden() -> Result<bool> {
    let Some((path, text)) = host_file()? else {
        return Ok(false);
    };
    passwords_forbidden_from(&text).with_context(|| format!("in {}", path.display()))
}

fn passwords_forbidden_from(text: &str) -> Result<bool> {
    let f: HostFile = toml::from_str(text)?;
    Ok(f.auth.passwords == HostPasswords::Forbid)
}

/// A sleeping database, as the hosting admin set it for this site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbSleep {
    /// Unused this long: put to sleep.
    pub idle: Duration,
    /// Starts the server (argv, no shell).
    pub wake: Vec<String>,
    /// Stops it cleanly.
    pub sleep: Vec<String>,
    pub wake_timeout: Duration,
}

pub(crate) fn host_file() -> Result<Option<(PathBuf, String)>> {
    let path = std::env::var_os(HOST_CONFIG_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PATH));
    match std::fs::read_to_string(&path) {
        Ok(t) => Ok(Some((path, t))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// The idle exit the hosting admin set for this process (`None`: never).
pub fn engine_idle_exit() -> Result<Option<Duration>> {
    if let Ok(v) = std::env::var(IDLE_EXIT_ENV)
        && !v.is_empty()
    {
        let s: u64 = v
            .parse()
            .with_context(|| format!("{IDLE_EXIT_ENV}={v}: expected seconds"))?;
        return Ok((s > 0).then(|| Duration::from_secs(s)));
    }
    let Some((path, text)) = host_file()? else {
        return Ok(None);
    };
    let site = std::env::var(SITE_ID_ENV).ok();
    idle_exit_from(&text, site.as_deref()).with_context(|| format!("in {}", path.display()))
}

fn idle_exit_from(text: &str, site: Option<&str>) -> Result<Option<Duration>> {
    let f: HostFile = toml::from_str(text)?;
    let s = site
        .and_then(|id| f.sites.get(id))
        .and_then(|l| l.engine_idle_exit_seconds)
        .or(f.defaults.engine_idle_exit_seconds)
        .unwrap_or(0);
    Ok((s > 0).then(|| Duration::from_secs(s)))
}

/// The sleeping database the hosting admin set for this site (`None`:
/// off, the default). Read from the host file only.
pub fn db_sleep() -> Result<Option<DbSleep>> {
    let Some((path, text)) = host_file()? else {
        return Ok(None);
    };
    let site = std::env::var(SITE_ID_ENV).ok();
    db_sleep_from(&text, site.as_deref(), crate::features::PRESET == "app")
        .with_context(|| format!("in {}", path.display()))
}

fn db_sleep_from(text: &str, site: Option<&str>, app: bool) -> Result<Option<DbSleep>> {
    let f: HostFile = toml::from_str(text)?;
    let own = site.and_then(|id| f.sites.get(id));
    let d = &f.defaults;
    // Web apps keep their database: the host-wide default does not apply.
    let secs = own
        .and_then(|l| l.db_sleep_seconds)
        .or(if app { None } else { d.db_sleep_seconds })
        .unwrap_or(0);
    if secs == 0 {
        return Ok(None);
    }
    let id = site.unwrap_or("");
    let cmd = |pick: fn(&Level) -> &Option<Vec<String>>, key: &str| -> Result<Vec<String>> {
        let v = own
            .and_then(|l| pick(l).clone())
            .or_else(|| pick(d).clone())
            .filter(|v| !v.is_empty())
            .with_context(|| format!("db_sleep_seconds is set, but {key} is not"))?;
        if v.iter().any(|a| a.contains("{site}")) && id.is_empty() {
            anyhow::bail!("{key} uses {{site}}, but {SITE_ID_ENV} is not set");
        }
        Ok(v.into_iter().map(|a| a.replace("{site}", id)).collect())
    };
    let timeout = own
        .and_then(|l| l.db_wake_timeout_seconds)
        .or(d.db_wake_timeout_seconds)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_WAKE_TIMEOUT)
        .max(Duration::from_secs(1));
    Ok(Some(DbSleep {
        idle: Duration::from_secs(secs),
        wake: cmd(|l| &l.db_wake_command, "db_wake_command")?,
        sleep: cmd(|l| &l.db_sleep_command, "db_sleep_command")?,
        wake_timeout: timeout,
    }))
}

/// Whether open live-region streams keep this site's engine and database
/// awake (the hosting admin's `live_keeps_awake`; off by default).
pub fn live_keeps_awake() -> Result<bool> {
    let Some((path, text)) = host_file()? else {
        return Ok(false);
    };
    let site = std::env::var(SITE_ID_ENV).ok();
    live_keeps_awake_from(&text, site.as_deref()).with_context(|| format!("in {}", path.display()))
}

fn live_keeps_awake_from(text: &str, site: Option<&str>) -> Result<bool> {
    let f: HostFile = toml::from_str(text)?;
    Ok(site
        .and_then(|id| f.sites.get(id))
        .and_then(|l| l.live_keeps_awake)
        .or(f.defaults.live_keeps_awake)
        .unwrap_or(false))
}

/// The slice every site unit runs in (`deploy/systemd`): the sites of a
/// host together never get more than the host minus its reserve
/// (DECISIONS.md, "The sites' slice and the host reserve", D033).
pub const SITES_SLICE: &str = "hammerwright-sites.slice";
/// Its parent: systemd nests slices by dashes.
pub const SITES_PARENT: &str = "hammerwright.slice";

/// The site units, as template names (`deploy/systemd`): all of them run in
/// [`SITES_SLICE`], each under the memory ceiling of one site.
pub const SITE_UNITS: &[&str] = &[
    "hammerwright-site@",
    "hammerwright-migrate@",
    "hammerwright-wake@",
    "hammerwright-pg@",
];

/// One site's memory ceiling, in percent of the sites' slice, when
/// `[reserve] site_memory_percent` says nothing (D042).
const DEFAULT_SITE_PERCENT: i64 = 75;
/// The smallest ceiling accepted: below it an engine may not start.
const MIN_CEILING: u64 = 64 * MIB;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// The smallest reserve accepted: below this the OS, sshd and the control
/// room can't be counted on while every site is at its limit.
pub const MIN_RESERVE: Share = Share {
    memory: 256 * MIB,
    cpu_percent: 10,
    tasks: 512,
};
/// What must be left for the sites, or no site could run at all.
const MIN_SITES: Share = Share {
    memory: 128 * MIB,
    cpu_percent: 25,
    tasks: 256,
};

/// An amount of a machine: all of it, the reserve, or the sites' part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share {
    /// Bytes.
    pub memory: u64,
    /// Percent of one CPU, as systemd's `CPUQuota=` (4 CPUs: 400).
    pub cpu_percent: u64,
    /// Processes and threads.
    pub tasks: u64,
}

impl std::fmt::Display for Share {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} MiB memory, {}.{:02} CPUs, {} tasks",
            self.memory / MIB,
            self.cpu_percent / 100,
            self.cpu_percent % 100,
            self.tasks
        )
    }
}

/// `[reserve]`: what the hosting admin set instead of the defaults. Kept as
/// written and checked only where it is used, so a bad size stops
/// `engine host slice` and not the sites' engines.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReserveConfig {
    /// A size with its unit: `"1536M"`, `"2G"`.
    memory: Option<String>,
    /// CPUs, in fractions: `0.5`.
    cpu: Option<f64>,
    tasks: Option<u64>,
    /// The storage floor ([`storage_floor`]), a size like `memory`.
    storage: Option<String>,
    /// One site's memory ceiling, in percent of the sites' part.
    site_memory_percent: Option<i64>,
}

/// How a host is divided between its reserve and its sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlicePlan {
    pub host: Share,
    pub reserve: Share,
    /// The slice's hard limits: `host` minus `reserve`.
    pub sites: Share,
    /// The most memory one unit of a site may use, in bytes: below
    /// `sites.memory`, so a runaway site is stopped at its own limit, where
    /// the kernel can only kill inside it (D042). A safety net, not a quota.
    pub site_memory: u64,
    /// The memory the sites keep under the host's memory pressure
    /// (`MemoryLow=` of the slice and of its parent), which the PSI
    /// supervisor divides among the running sites as their `memory.low`.
    /// A child's `memory.low` protects only within its parents' (D011).
    pub protected: u64,
}

/// The reserve of a machine of this size, when `[reserve]` says nothing:
/// an eighth of the memory (512 MiB to 8 GiB), a tenth of the CPUs (0.25
/// to 2) and an eighth of the tasks (4096 to 32768), and never more than
/// half the machine unless [`MIN_RESERVE`] needs it.
pub fn default_reserve(host: Share) -> Share {
    let part = |v: u64, low: u64, high: u64, total: u64, min: u64| {
        v.clamp(low, high).min(total / 2).max(min)
    };
    Share {
        // Whole MiB, so the figures read well.
        memory: part(
            host.memory / 8 / MIB * MIB,
            512 * MIB,
            8 * GIB,
            host.memory / MIB * MIB,
            MIN_RESERVE.memory,
        ),
        cpu_percent: part(
            host.cpu_percent / 10,
            25,
            200,
            host.cpu_percent,
            MIN_RESERVE.cpu_percent,
        ),
        tasks: part(host.tasks / 8, 4096, 32768, host.tasks, MIN_RESERVE.tasks),
    }
}

/// The sites' hard limits: `host` minus `reserve`. Refuses a reserve under
/// [`MIN_RESERVE`], and one that leaves the sites too little to run.
pub fn sites_share(host: Share, reserve: Share) -> Result<Share> {
    let left = |what: &str, host: u64, reserve: u64, min: u64, sites_min: u64, unit: &str| {
        if reserve < min {
            anyhow::bail!(
                "[reserve] {what}: {reserve}{unit} is below the minimum reserve of {min}{unit}"
            );
        }
        match host.checked_sub(reserve) {
            Some(l) if l >= sites_min => Ok(l),
            _ => anyhow::bail!(
                "[reserve] {what}: {reserve}{unit} of this host's {host}{unit} leaves the sites \
                 less than {sites_min}{unit}"
            ),
        }
    };
    Ok(Share {
        memory: MIB
            * left(
                "memory",
                host.memory / MIB,
                reserve.memory.div_ceil(MIB),
                MIN_RESERVE.memory / MIB,
                MIN_SITES.memory / MIB,
                " MiB",
            )?,
        cpu_percent: left(
            "cpu",
            host.cpu_percent,
            reserve.cpu_percent,
            MIN_RESERVE.cpu_percent,
            MIN_SITES.cpu_percent,
            "% of a CPU",
        )?,
        tasks: left(
            "tasks",
            host.tasks,
            reserve.tasks,
            MIN_RESERVE.tasks,
            MIN_SITES.tasks,
            "",
        )?,
    })
}

/// The smallest storage floor accepted.
const MIN_FLOOR: u64 = 64 * MIB;

/// The disk space kept free when `[reserve] storage` says nothing: a
/// twentieth of the filesystem (512 MiB to 5 GiB), and never more than a
/// quarter of it.
pub fn default_storage_floor(total: u64) -> u64 {
    (total / 20)
        .clamp(512 * MIB, 5 * GIB)
        .min(total / 4)
        .next_multiple_of(MIB)
}

/// `[reserve] storage` of the host file (`None`: not set, the floor follows
/// the filesystem's size).
pub fn storage_floor_set() -> Result<Option<u64>> {
    match host_file()? {
        Some((path, text)) => {
            storage_floor_from(&text).with_context(|| format!("in {}", path.display()))
        }
        None => Ok(None),
    }
}

fn storage_floor_from(text: &str) -> Result<Option<u64>> {
    let set = toml::from_str::<HostFile>(text)?.reserve.storage;
    let Some(floor) = set.map(|s| size("storage", &s)).transpose()? else {
        return Ok(None);
    };
    if floor < MIN_FLOOR {
        anyhow::bail!(
            "[reserve] storage: {} MiB is below the minimum of {} MiB",
            floor / MIB,
            MIN_FLOOR / MIB
        );
    }
    Ok(Some(floor))
}

fn size(key: &str, s: &str) -> Result<u64> {
    let unit = match s.trim().as_bytes().last() {
        Some(b'K') => 1 << 10,
        Some(b'M') => MIB,
        Some(b'G') => GIB,
        _ => 0,
    };
    s.trim()
        .strip_suffix(['K', 'M', 'G'])
        .and_then(|n| n.trim().parse::<u64>().ok())
        .and_then(|n| n.checked_mul(unit))
        .with_context(|| {
            format!("[reserve] {key} = {s:?}: expected a whole number and a unit, such as \"1536M\" or \"2G\"")
        })
}

/// `percent` of the sites' memory, in whole MiB. Refuses a share that is no
/// ceiling (the slice's own limit would come first, for every site at once)
/// and one too small to run a site in.
fn site_ceiling(sites_memory: u64, percent: i64) -> Result<u64> {
    if !(10..=95).contains(&percent) {
        anyhow::bail!(
            "[reserve] site_memory_percent = {percent}: expected 10 to 95 (percent of the \
             sites' memory that one site may use)"
        );
    }
    let ceiling = sites_memory / MIB * percent as u64 / 100 * MIB;
    if ceiling < MIN_CEILING {
        anyhow::bail!(
            "[reserve] site_memory_percent = {percent}: {percent}% of the sites' {} MiB leaves \
             one site {} MiB, less than the {} MiB it needs",
            sites_memory / MIB,
            ceiling / MIB,
            MIN_CEILING / MIB
        );
    }
    Ok(ceiling)
}

fn slice_plan_from(text: &str, host: Share) -> Result<SlicePlan> {
    let set = toml::from_str::<HostFile>(text)?.reserve;
    let mut reserve = default_reserve(host);
    if let Some(m) = &set.memory {
        reserve.memory = size("memory", m)?;
    }
    if let Some(c) = set.cpu {
        // A negative number or NaN becomes 0, which is below the minimum.
        reserve.cpu_percent = (c * 100.0).round() as u64;
    }
    if let Some(t) = set.tasks {
        reserve.tasks = t;
    }
    // Not part of the plan, but checked with it: `engine host slice` is what
    // accepts a new host file, and the engine only warns about a bad floor
    // and uses the default.
    storage_floor_from(text)?;
    let sites = sites_share(host, reserve)?;
    Ok(SlicePlan {
        host,
        reserve,
        sites,
        site_memory: site_ceiling(
            sites.memory,
            set.site_memory_percent.unwrap_or(DEFAULT_SITE_PERCENT),
        )?,
        protected: sites.memory / MIB * crate::supervisor::settings_text(text)?.protect_percent
            / 100
            * MIB,
    })
}

/// This machine divided by the host file's `[reserve]`, or by the defaults.
pub fn slice_plan() -> Result<SlicePlan> {
    let host = crate::resources::machine()?;
    match host_file()? {
        Some((path, text)) => {
            slice_plan_from(&text, host).with_context(|| format!("in {}", path.display()))
        }
        None => slice_plan_from("", host),
    }
}

impl SlicePlan {
    /// The drop-in for [`SITES_SLICE`] that sets these limits. No swap: at
    /// `MemoryMax` the kernel would move the sites' memory to the host's swap
    /// and load its disk. It is here too for hosts with an older slice unit.
    pub fn drop_in(&self) -> String {
        format!(
            "# Written by `engine host slice`; a change made here is lost at its next run.\n\
             # Change [reserve] in the host file (/etc/hammerwright/host.toml) instead.\n\
             #   host:    {}\n\
             #   reserve: {}\n\
             [Slice]\n\
             MemoryMax={}M\n\
             MemorySwapMax=0\n\
             MemoryLow={}M\n\
             CPUQuota={}%\n\
             TasksMax={}\n",
            self.host,
            self.reserve,
            self.sites.memory / MIB,
            self.protected / MIB,
            self.sites.cpu_percent,
            self.sites.tasks
        )
    }

    /// The drop-in for each of [`SITE_UNITS`]: one site's memory ceiling.
    /// The same for every site; there is nothing to tune per site.
    pub fn unit_drop_in(&self) -> String {
        format!(
            "# Written by `engine host slice`; a change made here is lost at its next run.\n\
             # Change [reserve] site_memory_percent in the host file\n\
             # (/etc/hammerwright/host.toml) instead.\n\
             #   one site at most {} MiB of the sites' {} MiB\n\
             [Service]\n\
             MemoryMax={}M\n\
             MemorySwapMax=0\n",
            self.site_memory / MIB,
            self.sites.memory / MIB,
            self.site_memory / MIB
        )
    }

    /// Every drop-in of this plan: its path under systemd's unit folder, and
    /// its text.
    pub fn drop_ins(&self) -> Vec<(String, String)> {
        let mut files = vec![(format!("{SITES_SLICE}.d/50-reserve.conf"), self.drop_in())];
        files.extend(SITE_UNITS.iter().map(|unit| {
            (
                format!("{unit}.service.d/50-ceiling.conf"),
                self.unit_drop_in(),
            )
        }));
        files.push((
            format!("{SITES_PARENT}.d/50-reserve.conf"),
            self.parent_drop_in(),
        ));
        files
    }

    /// The drop-in for [`SITES_PARENT`]: the same protection, since a
    /// slice's `memory.low` counts only within its parent's.
    pub fn parent_drop_in(&self) -> String {
        format!(
            "# Written by `engine host slice`; a change made here is lost at its next run.\n\
             # Change [supervisor] protect_percent in the host file\n\
             # (/etc/hammerwright/host.toml) instead.\n\
             [Slice]\n\
             MemoryLow={}M\n",
            self.protected / MIB
        )
    }
}

static IDLE_EXITED: AtomicBool = AtomicBool::new(false);

/// Whether the server stopped for its idle exit (not a signal).
pub fn idle_exited() -> bool {
    IDLE_EXITED.load(Ordering::Acquire)
}

pub(crate) fn note_idle_exit() {
    IDLE_EXITED.store(true, Ordering::Release);
}

/// How long the server keeps answering after a shutdown signal, with its
/// readiness check (`/_engine/ready`) failing, so a load balancer takes it
/// out of the pool before it stops taking connections. Unset or 0: no
/// drain (one engine process, nothing to leave). At most [`DRAIN_MAX`].
pub const DRAIN_ENV: &str = "ENGINE_DRAIN_SECONDS";
/// The longest drain (systemd's stop timeout is 90 s by default).
pub const DRAIN_MAX: std::time::Duration = std::time::Duration::from_secs(60);

static DRAINING: AtomicBool = AtomicBool::new(false);

/// Whether the server is draining (a shutdown was asked for).
pub fn draining() -> bool {
    DRAINING.load(Ordering::Acquire)
}

static DRAIN_START: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) fn begin_drain() {
    DRAINING.store(true, Ordering::Release);
    DRAIN_START.notify_waiters();
}

/// Resolves when draining begins (at once if it has): what a node gives up
/// first on SIGTERM, such as the publish leader lock, waits on this.
pub async fn wait_drain() {
    loop {
        let n = DRAIN_START.notified();
        tokio::pin!(n);
        n.as_mut().enable();
        if draining() {
            return;
        }
        n.await;
    }
}

/// The drain period from [`DRAIN_ENV`].
pub fn drain_period() -> std::time::Duration {
    std::env::var(DRAIN_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(std::time::Duration::from_secs)
        .unwrap_or_default()
        .min(DRAIN_MAX)
}

/// Resolves after `quiet` with no request (counted by the server) while
/// `busy` (running jobs) said nothing was running.
pub async fn idle(quiet: Duration, busy: Option<Arc<dyn Fn() -> bool + Send + Sync>>) {
    let step = (quiet / 10).clamp(Duration::from_millis(100), Duration::from_secs(5));
    let mut tick = tokio::time::interval(step);
    tick.tick().await;
    let mut seen = crate::memory::requests();
    let mut since = tokio::time::Instant::now();
    loop {
        tick.tick().await;
        let now = crate::memory::requests();
        if now != seen || busy.as_ref().is_some_and(|b| b()) {
            seen = now;
            since = tokio::time::Instant::now();
        } else if since.elapsed() >= quiet {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_can_forbid_passwords() {
        assert!(!passwords_forbidden_from("").unwrap());
        assert!(!passwords_forbidden_from("[auth]\npasswords = \"allow\"\n").unwrap());
        assert!(passwords_forbidden_from("[auth]\npasswords = \"forbid\"\n").unwrap());
        assert!(passwords_forbidden_from("[auth]\npasswords = \"maybe\"\n").is_err());
        assert!(passwords_forbidden_from("[auth]\ntotp = 1\n").is_err());
    }

    #[test]
    fn site_level_wins_over_defaults() {
        let t = "[defaults]\nengine_idle_exit_seconds = 600\n[sites.blog]\nengine_idle_exit_seconds = 0\n[sites.shop]\nengine_idle_exit_seconds = 30\n";
        assert_eq!(idle_exit_from(t, Some("blog")).unwrap(), None);
        assert_eq!(
            idle_exit_from(t, Some("shop")).unwrap(),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            idle_exit_from(t, Some("other")).unwrap(),
            Some(Duration::from_secs(600))
        );
        assert_eq!(idle_exit_from("", None).unwrap(), None);
        assert!(idle_exit_from("[defaults]\nnonsense = 1\n", None).is_err());
    }

    #[test]
    fn database_sleep_per_site_and_never_by_default_for_apps() {
        let t = r#"
[defaults]
db_sleep_seconds = 600
db_wake_command = ["hook", "wake", "systemd:hammerwright-pg@{site}.service"]
db_sleep_command = ["hook", "sleep", "systemd:hammerwright-pg@{site}.service"]
[sites.blog]
db_wake_timeout_seconds = 20
[sites.shop]
db_sleep_seconds = 0
[sites.app]
db_sleep_seconds = 120
"#;
        let blog = db_sleep_from(t, Some("blog"), false).unwrap().unwrap();
        assert_eq!(blog.idle, Duration::from_secs(600));
        assert_eq!(
            blog.wake,
            ["hook", "wake", "systemd:hammerwright-pg@blog.service"]
        );
        assert_eq!(blog.sleep[1], "sleep");
        assert_eq!(blog.wake_timeout, Duration::from_secs(20));
        assert_eq!(db_sleep_from(t, Some("shop"), false).unwrap(), None);
        // The app preset: not from [defaults], only from its own entry.
        assert_eq!(db_sleep_from(t, Some("blog"), true).unwrap(), None);
        let app = db_sleep_from(t, Some("app"), true).unwrap().unwrap();
        assert_eq!(app.idle, Duration::from_secs(120));
        assert_eq!(app.wake_timeout, DEFAULT_WAKE_TIMEOUT);
        // Off unless set; on without commands is an error.
        assert_eq!(db_sleep_from("", Some("blog"), false).unwrap(), None);
        assert!(db_sleep_from("[defaults]\ndb_sleep_seconds = 5\n", None, false).is_err());
        assert!(
            db_sleep_from(t, None, false).is_err(),
            "{{site}} needs the id"
        );
    }

    #[test]
    fn live_streams_keep_nothing_awake_unless_set() {
        let t = "[defaults]\nlive_keeps_awake = true\n[sites.blog]\nlive_keeps_awake = false\n";
        assert!(live_keeps_awake_from(t, Some("app")).unwrap());
        assert!(!live_keeps_awake_from(t, Some("blog")).unwrap());
        assert!(!live_keeps_awake_from("", None).unwrap());
    }

    #[tokio::test]
    async fn idle_waits_for_quiet_and_for_busy_work() {
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let b = busy.clone();
        let f = tokio::spawn(idle(
            Duration::from_millis(300),
            Some(Arc::new(move || {
                b.load(std::sync::atomic::Ordering::Relaxed)
            })),
        ));
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert!(!f.is_finished(), "a running job keeps it awake");
        busy.store(false, std::sync::atomic::Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(3), f)
            .await
            .expect("idle once the job is done")
            .unwrap();
    }

    fn machine(mib: u64, cpus: u64, tasks: u64) -> Share {
        Share {
            memory: mib * MIB,
            cpu_percent: cpus * 100,
            tasks,
        }
    }

    /// What `MemTotal` shows is a little under the installed memory.
    #[test]
    fn the_reserve_fits_the_machine() {
        for (name, host, reserve, sites) in [
            (
                "Pi, 4 GB",
                machine(3790, 4, 29_000),
                (512, 40, 4096),
                (3278, 360, 24_904),
            ),
            (
                "Pi, 8 GB",
                machine(8056, 4, 32_768),
                (1007, 40, 4096),
                (7049, 360, 28_672),
            ),
            (
                "4 cores, 16 GB",
                machine(15_990, 4, 127_000),
                (1998, 40, 15_875),
                (13_992, 360, 111_125),
            ),
            (
                "32 cores, 128 GB",
                machine(128_700, 32, 1_030_000),
                (8192, 200, 32_768),
                (120_508, 3000, 997_232),
            ),
            (
                "1 CPU, 1 GB",
                machine(960, 1, 7_600),
                (480, 25, 3800),
                (480, 75, 3800),
            ),
        ] {
            let share = |(mib, cpu_percent, tasks): (u64, u64, u64)| Share {
                memory: mib * MIB,
                cpu_percent,
                tasks,
            };
            let plan = slice_plan_from("", host).unwrap();
            assert_eq!(plan.reserve, share(reserve), "{name}");
            assert_eq!(plan.sites, share(sites), "{name}");
        }
    }

    #[test]
    fn the_host_file_wins_over_the_computed_reserve() {
        let host = machine(8056, 4, 32_768);
        let p = slice_plan_from("[reserve]\nmemory = \"2G\"\ncpu = 1\n", host).unwrap();
        assert_eq!(p.reserve.memory, 2 * GIB);
        assert_eq!(p.sites.memory, (8056 - 2048) * MIB);
        assert_eq!(p.sites.cpu_percent, 300);
        assert_eq!(p.reserve.tasks, default_reserve(host).tasks);
        let p = slice_plan_from("[reserve]\ncpu = 0.25\ntasks = 2000\n", host).unwrap();
        assert_eq!((p.sites.cpu_percent, p.sites.tasks), (375, 30_768));
        let d = p.drop_in();
        for l in [
            "[Slice]",
            "MemoryMax=7049M",
            "MemorySwapMax=0",
            "CPUQuota=375%",
            "TasksMax=30768",
        ] {
            assert!(d.lines().any(|x| x == l), "{l} in {d}");
        }
    }

    #[test]
    fn one_site_has_a_ceiling_below_the_slice() {
        // Three quarters of what the sites have together, on any machine.
        for (mib, ceiling) in [
            (3790, 2458),
            (8056, 5286),
            (15_990, 10_494),
            (128_700, 90_381),
            (960, 360),
        ] {
            let p = slice_plan_from("", machine(mib, 4, 32_768)).unwrap();
            assert_eq!(p.site_memory, ceiling * MIB, "{mib}");
            assert!(p.site_memory < p.sites.memory);
        }

        let host = machine(8056, 4, 32_768);
        let set = |v: &str| {
            slice_plan_from(&format!("[reserve]\nsite_memory_percent = {v}\n"), host)
                .map_err(|e| format!("{e:#}"))
        };
        assert_eq!(set("50").unwrap().site_memory, 3524 * MIB);
        assert_eq!(set("10").unwrap().site_memory, 704 * MIB);
        assert_eq!(set("95").unwrap().site_memory, 6696 * MIB);
        for v in ["9", "96", "100", "0", "-5"] {
            let e = set(v).unwrap_err();
            assert!(e.contains("expected 10 to 95"), "{v}: {e}");
        }
        // Too little to run in, though the percentage is allowed.
        let e = slice_plan_from(
            "[reserve]\nsite_memory_percent = 10\n",
            machine(960, 1, 7600),
        )
        .unwrap_err();
        assert!(format!("{e:#}").contains("less than the 64 MiB"), "{e:#}");
        // A wrong share stops `engine host slice`, not a site's engine.
        assert!(idle_exit_from("[reserve]\nsite_memory_percent = 400\n", None).is_ok());
    }

    #[test]
    fn every_site_unit_gets_the_ceiling() {
        let p = slice_plan_from("", machine(8056, 4, 32_768)).unwrap();
        let files = p.drop_ins();
        assert_eq!(
            files[0],
            (
                "hammerwright-sites.slice.d/50-reserve.conf".to_string(),
                p.drop_in()
            )
        );
        assert_eq!(files.len(), 6);
        assert_eq!(
            files[5],
            (
                "hammerwright.slice.d/50-reserve.conf".to_string(),
                p.parent_drop_in()
            )
        );
        // Half the sites' memory is kept for them, in the slice and above it.
        assert!(
            p.drop_in()
                .contains(&format!("\nMemoryLow={}M\n", p.sites.memory / MIB / 2))
        );
        assert!(
            p.parent_drop_in()
                .ends_with(&format!("\nMemoryLow={}M\n", p.protected / MIB))
        );
        let units: Vec<&str> = files[1..5].iter().map(|(f, _)| f.as_str()).collect();
        assert_eq!(
            units,
            [
                "hammerwright-site@.service.d/50-ceiling.conf",
                "hammerwright-migrate@.service.d/50-ceiling.conf",
                "hammerwright-wake@.service.d/50-ceiling.conf",
                "hammerwright-pg@.service.d/50-ceiling.conf",
            ]
        );
        for (_, text) in &files[1..5] {
            let set: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
            assert_eq!(set, ["[Service]", "MemoryMax=5286M", "MemorySwapMax=0"]);
        }
    }

    #[test]
    fn the_storage_floor_follows_the_disk_unless_set() {
        for (total, floor) in [
            (GIB, 256 * MIB),
            (8 * GIB, 512 * MIB),
            (32 * GIB, 1639 * MIB),
            (1000 * GIB, 5 * GIB),
        ] {
            assert_eq!(default_storage_floor(total), floor, "{total}");
        }
        assert_eq!(storage_floor_from("").unwrap(), None);
        let set = |v: &str| storage_floor_from(&format!("[reserve]\nstorage = \"{v}\"\n"));
        assert_eq!(set("20G").unwrap(), Some(20 * GIB));
        assert!(format!("{:#}", set("1M").unwrap_err()).contains("below the minimum"));
        assert!(format!("{:#}", set("5%").unwrap_err()).contains("[reserve] storage"));
    }

    #[test]
    fn a_reserve_too_small_or_too_big_is_refused() {
        let host = machine(8056, 4, 32_768);
        for (set, why) in [
            ("memory = \"255M\"", "below the minimum"),
            ("cpu = 0.05", "below the minimum"),
            ("cpu = -1.0", "below the minimum"),
            ("cpu = nan", "below the minimum"),
            ("tasks = 0", "below the minimum"),
            ("memory = \"8G\"", "leaves the sites"),
            ("memory = \"7950M\"", "leaves the sites"),
            ("cpu = 4", "leaves the sites"),
            ("tasks = 40000", "leaves the sites"),
            ("memory = \"1.5G\"", "expected a whole number"),
            ("memory = \"1073741824\"", "expected a whole number"),
            ("memory = \"99999999999999G\"", "expected a whole number"),
            ("storage = \"1M\"", "below the minimum"),
            ("storage = \"5%\"", "[reserve] storage"),
            ("swap = \"1G\"", "unknown field"),
        ] {
            let e = slice_plan_from(&format!("[reserve]\n{set}\n"), host).unwrap_err();
            assert!(format!("{e:#}").contains(why), "{set}: {e:#}");
        }
        // A machine too small for both.
        assert!(slice_plan_from("", machine(300, 1, 4000)).is_err());
        // A bad size stops `engine host slice`, not a site's engine.
        assert!(idle_exit_from("[reserve]\nmemory = \"lots\"\n", None).is_ok());
    }
}
