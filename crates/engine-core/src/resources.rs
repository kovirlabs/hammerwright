//! The machine's resources, for limits that scale with it: how many CPUs
//! this process may use and how much memory it may take, honouring
//! container limits (cgroup v2 `cpu.max` and `memory.max`, v1 equivalents).
//!
//! Limits are derived from these figures rather than fixed small caps, so a
//! large server uses its capacity and a small one is not overrun. Every
//! derived limit can still be overridden where it is configured.

use std::sync::OnceLock;

/// What this process may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resources {
    /// CPUs: the affinity mask, reduced by a cgroup CPU quota.
    pub cpus: usize,
    /// Bytes of memory: the machine's, or the container's limit if lower.
    pub memory: u64,
}

/// The figures, read once.
pub fn get() -> Resources {
    static R: OnceLock<Resources> = OnceLock::new();
    *R.get_or_init(detect)
}

fn detect() -> Resources {
    let cpus = match cpu_quota() {
        Some(q) => cpus_for(allowed_cpus(), q),
        // The affinity mask, and a cgroup v1 quota.
        None => std::thread::available_parallelism().map_or(1, |n| n.get()),
    };
    let machine = meminfo_total().unwrap_or(1 << 30);
    let memory = cgroup_memory_limit()
        .map(|l| l.min(machine))
        .unwrap_or(machine);
    Resources { cpus, memory }
}

/// A quota's part of a CPU counts as a whole one: the sites' slice of a
/// 4-CPU host has 3.6 (DECISIONS.md, D033), and three threads could never
/// use it all. (`available_parallelism` rounds down.)
fn cpus_for(allowed: usize, quota: f64) -> usize {
    allowed.min(quota.ceil() as usize).max(1)
}

/// The lowest cgroup v2 CPU quota on this process's group or a parent, in
/// CPUs (`None`: none, or cgroup v1).
fn cpu_quota() -> Option<f64> {
    let cg = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = cg.lines().find_map(|l| l.strip_prefix("0::/"))?;
    std::path::Path::new("/sys/fs/cgroup")
        .join(path)
        .ancestors()
        .take_while(|p| p.starts_with("/sys/fs/cgroup"))
        .filter_map(|p| parse_cpu_max(&std::fs::read_to_string(p.join("cpu.max")).ok()?))
        .reduce(f64::min)
}

/// A `cpu.max` file (`360000 100000`) in CPUs; `None` for `max`.
pub fn parse_cpu_max(s: &str) -> Option<f64> {
    let (quota, period) = s.trim().split_once(' ')?;
    let (quota, period): (f64, f64) = (quota.parse().ok()?, period.parse().ok()?);
    (period > 0.0).then(|| quota / period)
}

/// The CPUs in this process's affinity mask.
fn allowed_cpus() -> usize {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: cpu_set_t is plain bits, and sched_getaffinity writes only
        // the set it is given, up to the size it is given.
        let n = unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            match libc::sched_getaffinity(0, std::mem::size_of_val(&set), &mut set) {
                0 => libc::CPU_COUNT(&set),
                _ => 0,
            }
        };
        if n > 0 {
            return n as usize;
        }
    }
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// The whole machine, whatever this process may use of it: what the host's
/// reserve is taken from (`crate::host`).
pub fn machine() -> anyhow::Result<crate::host::Share> {
    use anyhow::Context;
    let number = |path: &str| -> anyhow::Result<u64> {
        std::fs::read_to_string(path)
            .with_context(|| format!("reading {path}"))?
            .trim()
            .parse()
            .with_context(|| format!("reading {path}"))
    };
    let cpus = std::fs::read_to_string("/sys/devices/system/cpu/online")
        .ok()
        .and_then(|s| count_cpu_list(s.trim()))
        .context("counting the CPUs in /sys/devices/system/cpu/online")?;
    Ok(crate::host::Share {
        memory: meminfo_total().context("reading MemTotal in /proc/meminfo")?,
        cpu_percent: cpus as u64 * 100,
        // Whichever the kernel reaches first.
        tasks: number("/proc/sys/kernel/pid_max")?.min(number("/proc/sys/kernel/threads-max")?),
    })
}

/// Where the figures come from, for `engine doctor`.
pub fn describe() -> (String, String) {
    let cpus = format!(
        "{} (CPUs this process may run on, after any container CPU quota; {} online)",
        get().cpus,
        std::fs::read_to_string("/sys/devices/system/cpu/online")
            .ok()
            .and_then(|s| count_cpu_list(s.trim()))
            .map_or_else(|| "?".to_string(), |n| n.to_string())
    );
    let machine = meminfo_total();
    let mem = match (cgroup_memory_limit(), machine) {
        (Some(l), Some(m)) if l < m => format!(
            "{} MiB (container memory limit; the machine has {} MiB)",
            l >> 20,
            m >> 20
        ),
        (_, Some(m)) => format!("{} MiB (the machine's; no lower container limit)", m >> 20),
        (_, None) => format!(
            "{} MiB (assumed: /proc/meminfo unreadable)",
            get().memory >> 20
        ),
    };
    (cpus, mem)
}

/// Count a CPU list such as `0-3,8,10-11`.
/// The open-file limit (soft, hard). Every open connection is a file,
/// and a live-region stream stays open: the soft limit (1024 under
/// systemd unless the unit says otherwise) would bound streams long
/// before memory does.
pub fn open_files() -> Option<(u64, u64)> {
    #[cfg(target_os = "linux")]
    {
        let mut r = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit writes only the struct it is given.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) } == 0 {
            return Some((r.rlim_cur, r.rlim_max));
        }
    }
    None
}

/// Raise the soft open-file limit to the hard one (any process may), as
/// servers do: the engine never uses `select()`, whose sets stop at 1024.
/// Returns the limit now in force.
pub fn raise_open_files() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let (soft, hard) = open_files()?;
        if soft < hard {
            let r = libc::rlimit {
                rlim_cur: hard,
                rlim_max: hard,
            };
            // SAFETY: setrlimit reads only the struct it is given.
            if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &r) } == 0 {
                return Some(hard);
            }
        }
        return Some(soft);
    }
    #[allow(unreachable_code)]
    None
}

fn count_cpu_list(s: &str) -> Option<usize> {
    let mut n = 0;
    for part in s.split(',').filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                n += b
                    .parse::<usize>()
                    .ok()?
                    .checked_sub(a.parse::<usize>().ok()?)?
                    + 1
            }
            None => {
                part.parse::<usize>().ok()?;
                n += 1;
            }
        }
    }
    Some(n)
}

fn meminfo_total() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

/// The memory limit of this process's cgroup, if it has one.
fn cgroup_memory_limit() -> Option<u64> {
    let cg = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    for line in cg.lines() {
        let mut parts = line.splitn(3, ':');
        let (_, controllers, path) = (parts.next()?, parts.next()?, parts.next()?);
        let path = path.trim_start_matches('/');
        let candidates: Vec<String> = if controllers.is_empty() {
            // cgroup v2: the limit may be set on this group or a parent.
            let mut v = Vec::new();
            let mut p = std::path::PathBuf::from("/sys/fs/cgroup").join(path);
            loop {
                v.push(p.join("memory.max").to_string_lossy().to_string());
                if !p.pop() || p.as_os_str() == "/sys/fs" {
                    break;
                }
            }
            v
        } else if controllers.split(',').any(|c| c == "memory") {
            vec![
                format!("/sys/fs/cgroup/memory/{path}/memory.limit_in_bytes"),
                "/sys/fs/cgroup/memory/memory.limit_in_bytes".to_string(),
            ]
        } else {
            continue;
        };
        let limit = candidates
            .iter()
            .filter_map(|f| std::fs::read_to_string(f).ok())
            .filter_map(|s| s.trim().parse::<u64>().ok())
            // v1 reports "no limit" as a huge number.
            .filter(|&l| l < (1 << 60))
            .min();
        if limit.is_some() {
            return limit;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn cpu_lists() {
        assert_eq!(super::count_cpu_list("0-3,8,10-11"), Some(7));
        assert_eq!(super::count_cpu_list("0"), Some(1));
        assert_eq!(super::count_cpu_list("x"), None);
    }

    #[test]
    fn part_of_a_cpu_in_a_quota_counts_as_one() {
        use super::{cpus_for, parse_cpu_max};
        assert_eq!(parse_cpu_max("max 100000\n"), None);
        assert_eq!(parse_cpu_max("360000 100000\n"), Some(3.6));
        assert_eq!(cpus_for(4, 3.6), 4);
        assert_eq!(cpus_for(4, 2.0), 2);
        assert_eq!(cpus_for(2, 3.6), 2);
        assert_eq!(cpus_for(4, 0.25), 1);
    }

    #[test]
    fn reads_the_whole_machine() {
        let m = super::machine().unwrap();
        assert!(m.memory >= super::get().memory);
        assert!(m.cpu_percent >= 100 && m.tasks > 0);
    }

    #[test]
    fn detects_something_sane() {
        let r = super::get();
        assert!(r.cpus >= 1);
        assert!(r.memory >= 16 << 20, "{r:?}");
    }
}
