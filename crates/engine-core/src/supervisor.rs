//! The per-host PSI supervisor (D011, D033; DECISIONS.md, "The PSI
//! supervisor"): elastic shares between the sites of one host.
//!
//! Every site starts from the same nominal share, computed and never tuned
//! per site: `memory.low` (a part of the sites' slice divided among the
//! running sites), `CPUWeight=` and `IOWeight=`. A site may burst past it
//! up to its ceiling (D042). When a neighbour's pressure (PSI `some avg10`)
//! goes over `pressure_high`, the site that uses the most of that resource
//! is tightened one step: its `memory.high` or its weight is lowered. The
//! neighbour's pressure must not be its own doing, so a site never counts
//! as that neighbour while it is held back on any resource, or while it is
//! busier overall than the burster (the sum of its parts of each
//! resource's use): a busy site's own pressure never holds back the quiet
//! site next to it, even where the quiet one uses more I/O or, once the
//! busy one is held back, more CPU (D011: hold back the busy site, never
//! the neighbour). Once
//! the pressure has stayed under `pressure_low` for `quiet_seconds`, every
//! tightened site is loosened one step. `memory.high` stays between the
//! nominal `memory.low` and the ceiling; a weight between an eighth of the
//! nominal one and the nominal one.
//!
//! This module only reads cgroupfs and decides; `engine host supervise`
//! applies each [`Change`] as runtime unit properties and logs it with its
//! [`Reason`]. The decisions are pure, so the tests run on a fake tree.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The only units the supervisor changes, as a template name.
pub const SITE_UNIT: &str = "hammerwright-site@";
/// Where the supervisor writes its state for the control room.
pub const STATE_ENV: &str = "ENGINE_SUPERVISOR_STATE";
const DEFAULT_STATE: &str = "/run/hammerwright-supervisor/state.json";

const MIB: u64 = 1 << 20;
/// Tightening one resource waits this long after its last change: PSI's
/// `avg10` needs about that long to show the step's effect.
pub const TIGHTEN_EVERY: Duration = Duration::from_secs(10);
/// `memory.high` moves by this part of the room between the nominal share
/// and the ceiling at each step.
const MEMORY_STEPS: u64 = 4;
/// A weight is halved at each step, down to the nominal one divided by this.
const WEIGHT_FLOOR_DIV: u64 = 8;

/// `[supervisor]` of the host file, as written.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SupervisorConfig {
    protect_percent: Option<u64>,
    cpu_weight: Option<u64>,
    io_weight: Option<u64>,
    pressure_high: Option<f64>,
    pressure_low: Option<f64>,
    quiet_seconds: Option<u64>,
    interval_seconds: Option<u64>,
}

/// The supervisor's settings: the defaults, each replaced by the host
/// file's key when it has one (host settings win, D011).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Percent of the sites' memory protected as `memory.low`, divided
    /// evenly among the running sites.
    pub protect_percent: u64,
    /// Every site's nominal `CPUWeight=` and `IOWeight=`.
    pub cpu_weight: u64,
    pub io_weight: u64,
    /// PSI `some avg10` (percent) at which a burster is tightened…
    pub pressure_high: f64,
    /// …and under which the quiet period counts.
    pub pressure_low: f64,
    pub quiet: Duration,
    pub interval: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            protect_percent: 50,
            cpu_weight: 100,
            io_weight: 100,
            pressure_high: 10.0,
            pressure_low: 2.0,
            quiet: Duration::from_secs(30),
            interval: Duration::from_secs(2),
        }
    }
}

fn settings_from(c: &SupervisorConfig) -> Result<Settings> {
    let d = Settings::default();
    let s = Settings {
        protect_percent: c.protect_percent.unwrap_or(d.protect_percent),
        cpu_weight: c.cpu_weight.unwrap_or(d.cpu_weight),
        io_weight: c.io_weight.unwrap_or(d.io_weight),
        pressure_high: c.pressure_high.unwrap_or(d.pressure_high),
        pressure_low: c.pressure_low.unwrap_or(d.pressure_low),
        quiet: c.quiet_seconds.map_or(d.quiet, Duration::from_secs),
        interval: c.interval_seconds.map_or(d.interval, Duration::from_secs),
    };
    if s.protect_percent > 90 {
        anyhow::bail!(
            "[supervisor] protect_percent = {}: expected 0 to 90",
            s.protect_percent
        );
    }
    for (k, w) in [("cpu_weight", s.cpu_weight), ("io_weight", s.io_weight)] {
        // systemd's range; under 8 a step would have nowhere to go.
        if !(8..=10000).contains(&w) {
            anyhow::bail!("[supervisor] {k} = {w}: expected 8 to 10000");
        }
    }
    if !(s.pressure_low > 0.0 && s.pressure_low < s.pressure_high && s.pressure_high <= 100.0) {
        anyhow::bail!(
            "[supervisor] pressure_low = {}, pressure_high = {}: expected 0 < low < high <= 100",
            s.pressure_low,
            s.pressure_high
        );
    }
    if s.quiet.is_zero() || !(1..=60).contains(&s.interval.as_secs()) {
        anyhow::bail!("[supervisor] quiet_seconds must be at least 1, interval_seconds 1 to 60");
    }
    Ok(s)
}

pub(crate) fn settings_text(text: &str) -> Result<Settings> {
    settings_from(&toml::from_str::<crate::host::HostFile>(text)?.supervisor)
}

/// This host's settings: `[supervisor]` of the host file over the defaults.
pub fn settings() -> Result<Settings> {
    match crate::host::host_file()? {
        Some((path, text)) => {
            settings_text(&text).with_context(|| format!("in {}", path.display()))
        }
        None => Ok(Settings::default()),
    }
}

// ----- reading cgroupfs ---------------------------------------------------------------

/// The resources the supervisor shares out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resource {
    Memory,
    Cpu,
    Io,
}

const RESOURCES: [Resource; 3] = [Resource::Memory, Resource::Cpu, Resource::Io];

impl Resource {
    fn file(self) -> &'static str {
        match self {
            Resource::Memory => "memory.pressure",
            Resource::Cpu => "cpu.pressure",
            Resource::Io => "io.pressure",
        }
    }
}

/// One cgroup's figures.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    /// PSI `some avg10` in percent: memory, CPU, IO.
    pub pressure: [f64; 3],
    /// `memory.current`, bytes.
    pub memory: u64,
    /// `cpu.stat` `usage_usec`, a counter.
    pub cpu_usec: u64,
    /// `io.stat` read and written bytes on every device, a counter.
    pub io_bytes: u64,
}

/// The slice and each running `hammerwright-site@` unit, by instance name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub slice: Reading,
    pub sites: BTreeMap<String, Reading>,
}

/// `some avg10=` of a PSI file.
pub fn some_avg10(text: &str) -> Option<f64> {
    text.lines()
        .find(|l| l.starts_with("some "))?
        .split_whitespace()
        .find_map(|f| f.strip_prefix("avg10="))?
        .parse()
        .ok()
}

fn read_one(dir: &Path) -> Option<Reading> {
    let read = |f: &str| std::fs::read_to_string(dir.join(f));
    // A unit that stopped just now has no files left.
    let memory = read("memory.current").ok()?.trim().parse().ok()?;
    let mut r = Reading {
        memory,
        ..Reading::default()
    };
    for (i, res) in RESOURCES.iter().enumerate() {
        r.pressure[i] = read(res.file())
            .ok()
            .and_then(|t| some_avg10(&t))
            .unwrap_or(0.0);
    }
    r.cpu_usec = read("cpu.stat")
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("usage_usec ")?.trim().parse().ok())
        })
        .unwrap_or(0);
    r.io_bytes = read("io.stat")
        .map(|t| {
            t.split_whitespace()
                .filter_map(|f| {
                    f.strip_prefix("rbytes=")
                        .or_else(|| f.strip_prefix("wbytes="))?
                        .parse::<u64>()
                        .ok()
                })
                .sum()
        })
        .unwrap_or(0);
    Some(r)
}

/// Whether the kernel reports pressure here (it doesn't with `psi=0`).
pub fn has_psi(slice: &Path) -> bool {
    slice.join("memory.pressure").is_file()
}

/// Reads the sites' slice at `slice` (its cgroup folder). A slice not
/// created yet has no sites.
pub fn read(slice: &Path) -> Snapshot {
    let mut snap = Snapshot {
        slice: read_one(slice).unwrap_or_default(),
        sites: BTreeMap::new(),
    };
    for e in std::fs::read_dir(slice).into_iter().flatten().flatten() {
        let name = e.file_name();
        let Some(site) = name
            .to_str()
            .and_then(|n| n.strip_prefix(SITE_UNIT)?.strip_suffix(".service"))
        else {
            continue;
        };
        if let Some(r) = read_one(&e.path()) {
            snap.sites.insert(site.to_string(), r);
        }
    }
    snap
}

// ----- deciding -----------------------------------------------------------------------

/// The fixed bounds from the slice plan ([`crate::host::SlicePlan`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// The sites' slice memory limit.
    pub sites_memory: u64,
    /// One site's ceiling (D042): `memory.high` never goes above it.
    pub ceiling: u64,
}

/// Why a site's share changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "why", rename_all = "kebab-case")]
pub enum Reason {
    /// The nominal share, set when the number of running sites changed.
    Nominal { sites: usize },
    /// A neighbour's pressure went over the threshold while this site used
    /// the most of the resource.
    Tightened {
        resource: Resource,
        pressure: f64,
        neighbour: String,
    },
    /// The pressure stayed low for the quiet period.
    Loosened {
        resource: Resource,
        quiet_seconds: u64,
    },
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Reason::Nominal { sites } => write!(f, "nominal share of {sites} running site(s)"),
            Reason::Tightened {
                resource,
                pressure,
                neighbour,
            } => write!(
                f,
                "tightened: {resource:?} pressure {pressure:.1}% on {neighbour} while this site \
                 used the most"
            ),
            Reason::Loosened {
                resource,
                quiet_seconds,
            } => write!(
                f,
                "loosened: {resource:?} pressure low for {quiet_seconds} s"
            ),
        }
    }
}

/// A unit property the supervisor sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Property {
    MemoryLow,
    MemoryHigh,
    CpuWeight,
    IoWeight,
}

impl Property {
    pub fn name(self) -> &'static str {
        match self {
            Property::MemoryLow => "MemoryLow",
            Property::MemoryHigh => "MemoryHigh",
            Property::CpuWeight => "CPUWeight",
            Property::IoWeight => "IOWeight",
        }
    }
}

/// Properties to set on one site's unit, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub site: String,
    /// `None`: `infinity`.
    pub set: Vec<(Property, Option<u64>)>,
    pub reason: Reason,
}

impl Change {
    pub fn unit(&self) -> String {
        format!("{SITE_UNIT}{}.service", self.site)
    }

    /// `Name=value` for `systemctl set-property`.
    pub fn assignments(&self) -> Vec<String> {
        self.set
            .iter()
            .map(|(p, v)| match v {
                Some(v) => format!("{}={v}", p.name()),
                None => format!("{}=infinity", p.name()),
            })
            .collect()
    }
}

/// One site's share as the supervisor last set it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Share {
    pub memory_low: u64,
    /// `None`: no `memory.high` (only the ceiling).
    pub memory_high: Option<u64>,
    pub cpu_weight: u64,
    pub io_weight: u64,
}

struct Site {
    share: Share,
    prev_cpu: u64,
    prev_io: u64,
    reason: Reason,
    changed: Duration,
}

/// The supervisor's memory between ticks.
pub struct Supervisor {
    s: Settings,
    b: Bounds,
    sites: BTreeMap<String, Site>,
    /// Last tightening or loosening, per resource.
    last: [Option<Duration>; 3],
    /// Since when the pressure has been under `pressure_low`, per resource.
    quiet_since: [Option<Duration>; 3],
}

impl Supervisor {
    pub fn new(s: Settings, b: Bounds) -> Self {
        Supervisor {
            s,
            b,
            sites: BTreeMap::new(),
            last: [None; 3],
            quiet_since: [None; 3],
        }
    }

    /// Each running site's protected memory: `protect_percent` of the
    /// sites' memory, divided evenly, in whole MiB, at most the ceiling.
    pub fn nominal_low(&self, running: usize) -> u64 {
        if running == 0 {
            return 0;
        }
        (self.b.sites_memory / MIB * self.s.protect_percent / 100 / running as u64 * MIB)
            .min(self.b.ceiling / MIB * MIB)
    }

    fn nominal_weight(&self, r: Resource) -> u64 {
        match r {
            Resource::Io => self.s.io_weight,
            _ => self.s.cpu_weight,
        }
    }

    /// Forget a site, so the next tick sets its nominal share again (after
    /// a change could not be applied).
    pub fn forget(&mut self, site: &str) {
        self.sites.remove(site);
    }

    fn tightened_on(&self, site: &Site, r: Resource) -> bool {
        match r {
            Resource::Memory => site.share.memory_high.is_some(),
            Resource::Cpu => site.share.cpu_weight < self.s.cpu_weight,
            Resource::Io => site.share.io_weight < self.s.io_weight,
        }
    }

    /// One look at the sites: the changes to apply, in order.
    pub fn tick(&mut self, snap: &Snapshot, now: Duration) -> Vec<Change> {
        let mut out = Vec::new();
        let running = snap.sites.len();
        let low = self.nominal_low(running);
        let set_changed =
            self.sites.len() != running || self.sites.keys().any(|k| !snap.sites.contains_key(k));
        self.sites.retain(|k, _| snap.sites.contains_key(k));
        // How much of each resource each site used since the last tick.
        let mut used: [BTreeMap<String, u64>; 3] = Default::default();
        for (name, r) in &snap.sites {
            let reason = Reason::Nominal { sites: running };
            match self.sites.get_mut(name) {
                None => {
                    let share = Share {
                        memory_low: low,
                        memory_high: None,
                        cpu_weight: self.s.cpu_weight,
                        io_weight: self.s.io_weight,
                    };
                    out.push(Change {
                        site: name.clone(),
                        set: vec![
                            (Property::MemoryLow, Some(low)),
                            (Property::MemoryHigh, None),
                            (Property::CpuWeight, Some(share.cpu_weight)),
                            (Property::IoWeight, Some(share.io_weight)),
                        ],
                        reason: reason.clone(),
                    });
                    self.sites.insert(
                        name.clone(),
                        Site {
                            share,
                            prev_cpu: r.cpu_usec,
                            prev_io: r.io_bytes,
                            reason,
                            changed: now,
                        },
                    );
                }
                Some(site) => {
                    if set_changed && site.share.memory_low != low {
                        site.share.memory_low = low;
                        // memory.high never below the protected share.
                        let mut set = vec![(Property::MemoryLow, Some(low))];
                        if let Some(h) = site.share.memory_high
                            && h < low
                        {
                            site.share.memory_high = Some(low);
                            set.push((Property::MemoryHigh, Some(low)));
                        }
                        out.push(Change {
                            site: name.clone(),
                            set,
                            reason: reason.clone(),
                        });
                        site.reason = reason;
                        site.changed = now;
                    }
                    used[1].insert(name.clone(), r.cpu_usec.saturating_sub(site.prev_cpu));
                    used[2].insert(name.clone(), r.io_bytes.saturating_sub(site.prev_io));
                    site.prev_cpu = r.cpu_usec;
                    site.prev_io = r.io_bytes;
                }
            }
            used[0].insert(name.clone(), r.memory);
        }
        // How busy each site is overall: the sum of its parts of each
        // resource's use (0 to 3).
        let mut load: BTreeMap<&str, f64> = BTreeMap::new();
        for u in &used {
            let total: u64 = u.values().sum();
            if total == 0 {
                continue;
            }
            for (name, v) in u {
                *load.entry(name.as_str()).or_default() += *v as f64 / total as f64;
            }
        }
        let held: Vec<String> = self
            .sites
            .iter()
            .filter(|(_, s)| RESOURCES.iter().any(|r| self.tightened_on(s, *r)))
            .map(|(k, _)| k.clone())
            .collect();
        for (i, res) in RESOURCES.into_iter().enumerate() {
            self.resource(i, res, snap, &used[i], &load, &held, low, now, &mut out);
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn resource(
        &mut self,
        i: usize,
        res: Resource,
        snap: &Snapshot,
        used: &BTreeMap<String, u64>,
        load: &BTreeMap<&str, f64>,
        held: &[String],
        low: u64,
        now: Duration,
        out: &mut Vec<Change>,
    ) {
        // The burster: the site using the most, and more than an even part.
        // With one site there is no neighbour to protect.
        let n = snap.sites.len() as u64;
        let total: u64 = used.values().sum();
        let burster = used
            .iter()
            .filter(|(name, u)| {
                n >= 2
                    && **u * n > total
                    && (res != Resource::Memory || **u > low)
                    && self.sites.contains_key(*name)
            })
            .max_by_key(|(_, u)| **u)
            .map(|(name, _)| name.clone());
        let p = |r: &Reading| r.pressure[i];
        let busy = |name: &str| load.get(name).copied().unwrap_or(0.0);
        // A victim's pressure must be someone else's doing: not a site held
        // back on any resource (its own step squeezes it), nor one busier
        // overall than the burster (it is the cause, not the neighbour).
        if let Some(b) = &burster
            && self.last[i].is_none_or(|t| now.saturating_sub(t) >= TIGHTEN_EVERY)
            && let Some((victim, vp)) = snap
                .sites
                .iter()
                .filter(|(name, _)| *name != b && !held.contains(*name) && busy(name) <= busy(b))
                .map(|(name, r)| (name, p(r)))
                .max_by(|a, b| a.1.total_cmp(&b.1))
            && vp >= self.s.pressure_high
        {
            let reason = Reason::Tightened {
                resource: res,
                pressure: vp,
                neighbour: victim.clone(),
            };
            if let Some(c) = self.tighten(b, res, used[b], low, reason, now) {
                out.push(c);
                self.last[i] = Some(now);
                self.quiet_since[i] = None;
                return;
            }
        }
        // Quiet: no site that is not held back feels pressure.
        let worst = snap
            .sites
            .iter()
            .filter(|(name, _)| {
                self.sites
                    .get(*name)
                    .is_some_and(|s| !self.tightened_on(s, res))
            })
            .map(|(_, r)| p(r))
            .fold(0.0, f64::max);
        if worst >= self.s.pressure_low {
            self.quiet_since[i] = None;
            return;
        }
        let since = *self.quiet_since[i].get_or_insert(now);
        let from = self.last[i].map_or(since, |l| l.max(since));
        if now.saturating_sub(from) < self.s.quiet {
            return;
        }
        let names: Vec<String> = self
            .sites
            .iter()
            .filter(|(_, s)| self.tightened_on(s, res))
            .map(|(k, _)| k.clone())
            .collect();
        let reason = Reason::Loosened {
            resource: res,
            quiet_seconds: now.saturating_sub(since).as_secs(),
        };
        for name in &names {
            out.push(self.loosen(name, res, low, reason.clone(), now));
        }
        if !names.is_empty() {
            self.last[i] = Some(now);
        }
    }

    fn memory_step(&self, low: u64) -> u64 {
        (self.b.ceiling.saturating_sub(low) / MEMORY_STEPS / MIB * MIB).max(MIB)
    }

    fn tighten(
        &mut self,
        name: &str,
        res: Resource,
        used: u64,
        low: u64,
        reason: Reason,
        now: Duration,
    ) -> Option<Change> {
        let step = self.memory_step(low);
        let floor = (self.nominal_weight(res) / WEIGHT_FLOOR_DIV).max(1);
        let site = self.sites.get_mut(name)?;
        let set = match res {
            Resource::Memory => {
                let high = site.share.memory_high.unwrap_or(self.b.ceiling).min(used);
                let new = (high.saturating_sub(step) / MIB * MIB).max(low);
                if site.share.memory_high.is_some_and(|h| new >= h) {
                    return None;
                }
                site.share.memory_high = Some(new);
                (Property::MemoryHigh, Some(new))
            }
            Resource::Cpu | Resource::Io => {
                let (w, prop) = match res {
                    Resource::Cpu => (&mut site.share.cpu_weight, Property::CpuWeight),
                    _ => (&mut site.share.io_weight, Property::IoWeight),
                };
                let new = (*w / 2).max(floor);
                if new >= *w {
                    return None;
                }
                *w = new;
                (prop, Some(new))
            }
        };
        site.reason = reason.clone();
        site.changed = now;
        Some(Change {
            site: name.to_string(),
            set: vec![set],
            reason,
        })
    }

    fn loosen(
        &mut self,
        name: &str,
        res: Resource,
        low: u64,
        reason: Reason,
        now: Duration,
    ) -> Change {
        let step = self.memory_step(low);
        let ceiling = self.b.ceiling;
        let (cpu, io) = (self.s.cpu_weight, self.s.io_weight);
        let site = self.sites.get_mut(name).expect("a tightened site");
        let set = match res {
            Resource::Memory => {
                let new = site
                    .share
                    .memory_high
                    .map(|h| h + step)
                    .filter(|h| *h < ceiling);
                site.share.memory_high = new;
                (Property::MemoryHigh, new)
            }
            Resource::Cpu => {
                site.share.cpu_weight = (site.share.cpu_weight * 2).min(cpu);
                (Property::CpuWeight, Some(site.share.cpu_weight))
            }
            Resource::Io => {
                site.share.io_weight = (site.share.io_weight * 2).min(io);
                (Property::IoWeight, Some(site.share.io_weight))
            }
        };
        site.reason = reason.clone();
        site.changed = now;
        Change {
            site: name.to_string(),
            set: vec![set],
            reason,
        }
    }

    /// What the control room shows: every running site's share.
    /// `wall` is the Unix time of `now`.
    pub fn state(&self, now: Duration, wall: u64) -> State {
        State {
            at: wall,
            ceiling: self.b.ceiling,
            cpu_weight: self.s.cpu_weight,
            io_weight: self.s.io_weight,
            sites: self
                .sites
                .iter()
                .map(|(k, s)| {
                    let tightened = RESOURCES
                        .into_iter()
                        .filter(|r| self.tightened_on(s, *r))
                        .collect();
                    (
                        k.clone(),
                        SiteState {
                            share: s.share.clone(),
                            tightened,
                            reason: s.reason.clone(),
                            since: wall.saturating_sub(now.saturating_sub(s.changed).as_secs()),
                        },
                    )
                })
                .collect(),
        }
    }
}

// ----- the state file -----------------------------------------------------------------

/// The supervisor's state as written for the control room (read-only there).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// Unix time of the last look.
    pub at: u64,
    pub ceiling: u64,
    /// The nominal weights.
    pub cpu_weight: u64,
    pub io_weight: u64,
    pub sites: BTreeMap<String, SiteState>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteState {
    #[serde(flatten)]
    pub share: Share,
    /// Empty: the nominal share.
    pub tightened: Vec<Resource>,
    pub reason: Reason,
    /// Unix time of the last change.
    pub since: u64,
}

/// `ENGINE_SUPERVISOR_STATE`, or `/run/hammerwright-supervisor/state.json`.
pub fn state_path() -> PathBuf {
    std::env::var_os(STATE_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(|| DEFAULT_STATE.into(), PathBuf::from)
}

/// Written beside and renamed, so a reader never sees half.
pub fn write_state(path: &Path, state: &State) -> Result<()> {
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, serde_json::to_vec(state)?)
        .and_then(|()| std::fs::rename(&tmp, path))
        .with_context(|| format!("writing {}", path.display()))
}

/// The state, if a supervisor runs on this host and wrote one.
pub fn read_state(path: &Path) -> Option<State> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

// ----- what each site reads (the engine, and later the edge) ------------------------

/// The highest level a site is held back at ([`SiteShare::level`]).
pub const MAX_LEVEL: u8 = 3;

/// A published share older than this is ignored (the supervisor stopped):
/// the site goes back to its nominal behaviour.
pub const STALE_AFTER: u64 = 30;

/// Where the supervisor publishes one file per site, in a folder per site:
/// `<SITES_DIR>/<site>/share.json`. The site's unit binds only its own
/// folder (read-only) at [`SITE_SHARE_DIR`]; a future edge reads them here.
pub const SITES_DIR: &str = "/run/hammerwright-supervisor/sites";

/// The site's own folder inside its unit (`BindReadOnlyPaths=`).
pub const SITE_SHARE_DIR: &str = "/run/hammerwright-share";

/// The file's name in each folder.
pub const SHARE_FILE: &str = "share.json";

/// Overrides the file the engine reads (tests, and hosts without systemd).
pub const SHARE_ENV: &str = "ENGINE_HOST_SHARE";

/// Where the sites live: the supervisor makes a folder for each before it
/// runs, so the site's unit finds it to bind at its first start.
pub const SITES_ROOT: &str = "/srv/hammerwright";

/// One site's share as the site sees it: small, stable, read every few
/// seconds by the engine's admission and, later, by the edge (D011).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteShare {
    /// Unix time of the supervisor's last look.
    pub at: u64,
    /// 0: the nominal share; 1 to [`MAX_LEVEL`]: held back that many steps
    /// (the most on any resource).
    pub level: u8,
    /// The resources it is held back on.
    pub tightened: Vec<Resource>,
    /// Unix time of the last change.
    pub since: u64,
}

impl SiteShare {
    /// The level to act on at Unix time `now`: 0 once the file is stale.
    pub fn level_at(&self, now: u64) -> u8 {
        if now.saturating_sub(self.at) > STALE_AFTER {
            0
        } else {
            self.level.min(MAX_LEVEL)
        }
    }
}

impl Supervisor {
    /// How many steps `site` is held back, the most on any resource.
    fn level(&self, site: &Site) -> u8 {
        let low = site.share.memory_low;
        let memory = site.share.memory_high.map_or(0, |h| {
            let step = self.memory_step(low);
            self.b.ceiling.saturating_sub(h).div_ceil(step).max(1)
        });
        let weight = |nominal: u64, w: u64| (nominal / w.max(1)).max(1).ilog2() as u64;
        let level = memory
            .max(weight(self.s.cpu_weight, site.share.cpu_weight))
            .max(weight(self.s.io_weight, site.share.io_weight));
        level.min(u64::from(MAX_LEVEL)) as u8
    }

    /// Each running site's [`SiteShare`].
    pub fn shares(&self, now: Duration, wall: u64) -> Vec<(String, SiteShare)> {
        self.sites
            .iter()
            .map(|(k, s)| {
                let tightened: Vec<Resource> = RESOURCES
                    .into_iter()
                    .filter(|r| self.tightened_on(s, *r))
                    .collect();
                let level = if tightened.is_empty() {
                    0
                } else {
                    self.level(s).max(1)
                };
                (
                    k.clone(),
                    SiteShare {
                        at: wall,
                        level,
                        tightened,
                        since: wall.saturating_sub(now.saturating_sub(s.changed).as_secs()),
                    },
                )
            })
            .collect()
    }

    /// What a balancer across hosts would be told ([`Balancer`]).
    pub fn summary(&self, snap: &Snapshot, now: Duration, wall: u64) -> HostSummary {
        HostSummary {
            at: wall,
            sites_memory: self.b.sites_memory,
            ceiling: self.b.ceiling,
            pressure: snap.slice.pressure,
            sites: self
                .shares(now, wall)
                .into_iter()
                .map(|(name, share)| {
                    let site = &self.sites[&name];
                    let r = snap.sites.get(&name).cloned().unwrap_or_default();
                    // Held back as far as it goes on a resource, for a
                    // quiet period at least: this host can't give it more.
                    let would_move = share.level >= MAX_LEVEL
                        && now.saturating_sub(site.changed) >= self.s.quiet;
                    SiteSummary {
                        memory: r.memory,
                        pressure: r.pressure,
                        share: site.share.clone(),
                        level: share.level,
                        would_move,
                        site: name,
                    }
                })
                .collect(),
        }
    }
}

/// The site's own share file, read by the engine: `ENGINE_HOST_SHARE`, or
/// [`SITE_SHARE_DIR`]/[`SHARE_FILE`].
pub fn site_share_path() -> PathBuf {
    std::env::var_os(SHARE_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(|| Path::new(SITE_SHARE_DIR).join(SHARE_FILE), PathBuf::from)
}

/// Overrides [`SITES_DIR`] and the slice the supervisor watches (the memory
/// check runs one on an empty folder, never on a host's sites).
pub const SHARES_ENV: &str = "ENGINE_SUPERVISOR_SHARES";
pub const SLICE_ENV: &str = "ENGINE_SUPERVISOR_SLICE";

/// Where the supervisor publishes the sites' shares: `ENGINE_SUPERVISOR_SHARES`
/// or [`SITES_DIR`].
pub fn shares_dir() -> PathBuf {
    std::env::var_os(SHARES_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(|| SITES_DIR.into(), PathBuf::from)
}

/// The share, if a supervisor published one for this site.
pub fn read_site_share(path: &Path) -> Option<SiteShare> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Publish each running site's share under `dir`, and make a folder for
/// every site under `root` that has none yet (so its unit can bind it at
/// its first start). A folder's file is replaced, never the folder: a
/// running site's bind keeps seeing it.
pub fn publish_shares(dir: &Path, root: &Path, shares: &[(String, SiteShare)]) -> Result<()> {
    let ok = |n: &str| !n.is_empty() && !n.starts_with('.') && !n.contains('/');
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.flatten() {
            if let Some(n) = e.file_name().to_str()
                && ok(n)
                && e.file_type().is_ok_and(|t| t.is_dir())
            {
                let _ = std::fs::create_dir_all(dir.join(n));
            }
        }
    }
    for (name, share) in shares.iter().filter(|(n, _)| ok(n)) {
        let folder = dir.join(name);
        std::fs::create_dir_all(&folder).with_context(|| format!("making {}", folder.display()))?;
        let path = folder.join(SHARE_FILE);
        let tmp = path.with_extension("json.new");
        std::fs::write(&tmp, serde_json::to_vec(share)?)
            .and_then(|()| std::fs::rename(&tmp, &path))
            .with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

// ----- the interface for a balancer across hosts (beyond the stop line) -------------

/// One host as a balancer across hosts would see it (D011, D003, D004).
/// Nothing reads it yet: there is no balancer and no site moves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostSummary {
    pub at: u64,
    pub sites_memory: u64,
    pub ceiling: u64,
    /// The sites' slice: PSI `some avg10`, memory, CPU, IO.
    pub pressure: [f64; 3],
    pub sites: Vec<SiteSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteSummary {
    pub site: String,
    pub memory: u64,
    pub pressure: [f64; 3],
    pub share: Share,
    pub level: u8,
    /// A hint only: held back as far as this host goes for a quiet period;
    /// another host could give it more.
    pub would_move: bool,
}

/// Where a host's summary goes. The local one drops it; a balancer across
/// hosts would send it to its peers and never move a site by itself.
pub trait Balancer {
    /// Whether a summary is wanted (the supervisor skips building it).
    fn wants_summary(&self) -> bool;
    fn report(&mut self, summary: &HostSummary);
}

/// One host alone: nothing to balance with.
#[derive(Debug, Default, Clone, Copy)]
pub struct Local;

impl Balancer for Local {
    fn wants_summary(&self) -> bool {
        false
    }
    fn report(&mut self, _: &HostSummary) {}
}

/// When systemd cannot be reached (the bus is down, or refuses the
/// supervisor's connection), changes wait instead of being tried again at
/// every look: the wait doubles from one interval up to [`Backoff::MAX`],
/// and one change that goes through ends it. Pressure is still read and
/// the state still written meanwhile.
#[derive(Debug, Clone)]
pub struct Backoff {
    interval: Duration,
    wait: Duration,
    until: Duration,
}

impl Backoff {
    /// The longest wait between two tries.
    pub const MAX: Duration = Duration::from_secs(60);

    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            wait: Duration::ZERO,
            until: Duration::ZERO,
        }
    }

    /// Whether changes may be tried at `now` (time since the start).
    pub fn ready(&self, now: Duration) -> bool {
        now >= self.until
    }

    /// A change failed at `now`: wait longer before the next try. Returns
    /// the wait.
    pub fn failed(&mut self, now: Duration) -> Duration {
        self.wait = if self.wait.is_zero() {
            self.interval.max(Duration::from_secs(1))
        } else {
            (self.wait * 2).min(Self::MAX)
        }
        .min(Self::MAX);
        self.until = now + self.wait;
        self.wait
    }

    /// A change went through: try at every look again.
    pub fn succeeded(&mut self) {
        self.wait = Duration::ZERO;
        self.until = Duration::ZERO;
    }

    /// Whether it is waiting after a failure.
    pub fn backing_off(&self) -> bool {
        !self.wait.is_zero()
    }
}

#[cfg(test)]
mod tests;
