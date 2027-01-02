//! `engine host`: settings of the whole host, not of one site.
//!
//! `slice` turns the host's reserve (`engine_core::host`, `[reserve]` in
//! the host file) into the limits of `hammerwright-sites.slice`, the slice
//! every site unit runs in, and the memory ceiling of each site unit, and
//! `engine doctor` compares them with what the kernel enforces now
//! (DECISIONS.md, "The sites' slice and the host reserve", "One site's
//! memory ceiling").

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;
use engine_core::host::{self, SITE_UNITS, SITES_SLICE, SlicePlan};

const CGROUP_ROOT: &str = "/sys/fs/cgroup";
/// Where systemd looks for units, first match wins.
const UNIT_DIRS: &[&str] = &[
    "/etc/systemd/system",
    "/run/systemd/system",
    "/usr/local/lib/systemd/system",
    "/usr/lib/systemd/system",
];

#[derive(Subcommand)]
pub enum HostCmd {
    /// Print the systemd drop-ins that limit the sites: the most memory,
    /// CPU and tasks all sites may use together (hammerwright-sites.slice),
    /// which is this machine minus the reserve for the OS and the control
    /// room, and the most memory one site may use, a share of that
    /// ([reserve] in /etc/hammerwright/host.toml, else computed).
    Slice {
        /// Write the drop-ins under FOLDER instead of printing them.
        #[arg(
            long,
            value_name = "FOLDER",
            num_args = 0..=1,
            default_missing_value = "/etc/systemd/system"
        )]
        write: Option<PathBuf>,
    },
    /// Share the sites' slice out elastically (D011): every running site
    /// gets the same nominal memory.low, CPUWeight and IOWeight; when a
    /// neighbour's pressure (PSI) is high, the site using the most is held
    /// back a step (memory.high, weights), and let go again after a quiet
    /// period. Runs as hammerwright-supervisor.service; each change is set
    /// as runtime properties of hammerwright-site@*.service and logged
    /// with its reason ([supervisor] in /etc/hammerwright/host.toml).
    Supervise,
    /// Make the supervisor's system user, hammerwright-supervisor, which
    /// hammerwright-supervisor.service runs as and the polkit rule names:
    /// a system uid with its own group, no home, no login shell, in no
    /// other group. Root only; safe to run again.
    SupervisorUser,
}

pub fn run(cmd: HostCmd) -> Result<()> {
    match cmd {
        HostCmd::Slice { write } => {
            let files = host::slice_plan()?.drop_ins();
            let Some(folder) = write else {
                for (i, (file, text)) in files.iter().enumerate() {
                    let gap = if i == 0 { "" } else { "\n" };
                    print!("{gap}# {file}\n{text}");
                }
                return Ok(());
            };
            for (file, text) in &files {
                println!("Wrote {}.", write_drop_in(&folder, file, text)?.display());
            }
            println!(
                "Apply them with `systemctl daemon-reload`, then check them with `engine doctor`."
            );
        }
        HostCmd::Supervise => supervise()?,
        HostCmd::SupervisorUser => supervisor_user()?,
    }
    Ok(())
}

/// `engine host supervise`: look, decide, apply, write the state; forever.
fn supervise() -> Result<()> {
    use engine_core::supervisor::{self, Bounds, Supervisor};
    let plan = host::slice_plan()?;
    let settings = supervisor::settings()?;
    let mut sup = Supervisor::new(
        settings,
        Bounds {
            sites_memory: plan.sites.memory,
            ceiling: plan.site_memory,
        },
    );
    let slice = std::env::var_os(supervisor::SLICE_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(
            || {
                Path::new(CGROUP_ROOT)
                    .join(host::SITES_PARENT)
                    .join(SITES_SLICE)
            },
            PathBuf::from,
        );
    let state = supervisor::state_path();
    println!(
        "supervisor: watching {} every {} s; nominal CPUWeight={} IOWeight={}, {}% of {} MiB \
         protected, ceiling {} MiB, pressure {}% / {}%, quiet {} s",
        slice.display(),
        settings.interval.as_secs(),
        settings.cpu_weight,
        settings.io_weight,
        settings.protect_percent,
        plan.sites.memory >> 20,
        plan.site_memory >> 20,
        settings.pressure_high,
        settings.pressure_low,
        settings.quiet.as_secs()
    );
    let start = std::time::Instant::now();
    let mut warned = false;
    // One host alone: the interface a balancer across hosts would use.
    let mut balancer = supervisor::Local;
    let mut backoff = supervisor::Backoff::new(settings.interval);
    let (shares_dir, sites_root) = (supervisor::shares_dir(), Path::new(supervisor::SITES_ROOT));
    loop {
        if slice.is_dir() && !supervisor::has_psi(&slice) && !warned {
            eprintln!(
                "supervisor: WARNING the kernel reports no pressure (PSI) for {}: boot with psi=1, and \
                 without psi=0; nothing is tightened meanwhile",
                slice.display()
            );
            warned = true;
        }
        let now = start.elapsed();
        let snap = supervisor::read(&slice);
        for c in sup.tick(&snap, now) {
            if !backoff.ready(now) {
                // Set again from its nominal share once systemd answers.
                sup.forget(&c.site);
                continue;
            }
            let set = c.assignments();
            println!("supervisor: {} {} ({})", c.unit(), set.join(" "), c.reason);
            match set_property(&c.unit(), &set) {
                Ok(()) => backoff.succeeded(),
                Err(e) => {
                    let wait = backoff.failed(now);
                    eprintln!(
                        "supervisor: {} not changed: {e:#}; changes wait {} s",
                        c.unit(),
                        wait.as_secs()
                    );
                    // Set again from its nominal share at the next try.
                    sup.forget(&c.site);
                }
            }
        }
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if let Err(e) = supervisor::write_state(&state, &sup.state(now, wall)) {
            eprintln!("supervisor: {e:#}");
        }
        // What each site's engine (and later the edge) reads to queue its
        // visitors while it is held back.
        if let Err(e) = supervisor::publish_shares(&shares_dir, sites_root, &sup.shares(now, wall))
        {
            eprintln!("supervisor: {e:#}");
        }
        if supervisor::Balancer::wants_summary(&balancer) {
            supervisor::Balancer::report(&mut balancer, &sup.summary(&snap, now, wall));
        }
        std::thread::sleep(settings.interval);
    }
}

/// The supervisor's host user (D011): the polkit rule in deploy/polkit
/// names it, and it is the rule's only subject.
pub const SUPERVISOR_USER: &str = "hammerwright-supervisor";
const SUPERVISOR_UNIT: &str = "hammerwright-supervisor.service";
/// Its home in /etc/passwd: a folder that never exists, as for other
/// system users without one.
const NO_HOME: &str = "/nonexistent";

/// `engine host supervisor-user`: make the user as `engine control-room
/// install` makes the room's (D022), but with nothing else: no home, no
/// group but its own, no sudoers. Its one grant is the polkit rule.
fn supervisor_user() -> Result<()> {
    use crate::sysuser as p;
    if !p::is_root() {
        anyhow::bail!("`engine host supervisor-user` makes a system user: run it as root");
    }
    if p::passwd_entry(SUPERVISOR_USER).is_none() {
        p::host(
            p::USERADD,
            &[
                "--system",
                "--user-group",
                "--no-create-home",
                "--home-dir",
                NO_HOME,
                "--shell",
                p::NOLOGIN,
                SUPERVISOR_USER,
            ],
        )?;
        println!("Made the system user {SUPERVISOR_USER}.");
    } else {
        println!("The system user {SUPERVISOR_USER} is there already.");
    }
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    for w in supervisor_user_warnings(&passwd, &p::group_file(), true) {
        eprintln!("warning: {w}");
    }
    Ok(())
}

/// What is wrong with the supervisor's user, from the passwd and group
/// files' text; `installed`: its unit is on this host.
fn supervisor_user_warnings(passwd: &str, group: &str, installed: bool) -> Vec<String> {
    use crate::sysuser as p;
    let u = SUPERVISOR_USER;
    let Some(f) = passwd
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .find(|f| f.len() > 6 && f[0] == u)
    else {
        return if installed {
            vec![format!(
                "{SUPERVISOR_UNIT} is installed but the user {u} is not: run `engine host supervisor-user`"
            )]
        } else {
            Vec::new()
        };
    };
    let mut out = Vec::new();
    let (uid, gid) = (f[2].parse::<u32>().ok(), f[3].parse::<u32>().ok());
    if uid.is_none_or(|n| n == 0 || n >= 1000) {
        out.push(format!("{u} has uid {}, not a system uid", f[2]));
    }
    if !f[6].ends_with("/nologin") && !f[6].ends_with("/false") {
        out.push(format!("{u} has the login shell {}", f[6]));
    }
    for (name, g, members) in p::groups(group) {
        if Some(g) == gid && name != u {
            out.push(format!("{u}'s primary group is {name}, not its own"));
        }
        if members.contains(&u) {
            out.push(format!(
                "{u} is in the group {name}; it needs no group but its own (its one grant is the polkit rule)"
            ));
        }
    }
    out
}

/// Runtime properties (gone at reboot) of one site unit, through systemd
/// and the polkit rule that allows only this (deploy/polkit).
fn set_property(unit: &str, set: &[String]) -> Result<()> {
    let out = std::process::Command::new("systemctl")
        .args(["set-property", "--runtime", "--no-ask-password", unit])
        .args(set)
        .output()
        .context("running systemctl")?;
    if !out.status.success() {
        anyhow::bail!(
            "systemctl set-property: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

/// Written beside the target and renamed, so systemd never reads half.
fn write_drop_in(folder: &Path, file: &str, text: &str) -> Result<PathBuf> {
    let path = folder.join(file);
    // systemd reads only names that end in .conf.
    let tmp = path.with_extension("conf.new");
    std::fs::create_dir_all(path.parent().unwrap_or(folder))
        .and_then(|()| std::fs::write(&tmp, text))
        .and_then(|()| std::fs::rename(&tmp, &path))
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

pub(crate) fn doctor_report() -> String {
    let units: Vec<&Path> = UNIT_DIRS.iter().map(Path::new).collect();
    let mut out = report(Path::new(CGROUP_ROOT), &units, host::slice_plan());
    let installed = units.iter().any(|d| d.join(SUPERVISOR_UNIT).exists());
    let read = |f: &str| std::fs::read_to_string(f).unwrap_or_default();
    let warnings = supervisor_user_warnings(&read("/etc/passwd"), &read("/etc/group"), installed);
    if !warnings.is_empty() {
        out.push_str(&format!("\nSupervisor's host user ({SUPERVISOR_USER})\n"));
        for w in warnings {
            out.push_str(&format!("  warning: {w}\n"));
        }
    }
    out
}

/// The storage floor where this site writes, and what holds it
/// (`engine_core::storage`).
pub(crate) fn storage_report(site: &Path) -> String {
    use engine_core::storage::{self, Wall};
    let mut out =
        String::from("\nStorage floor (disk space sites can't use, the hosting admin's)\n");
    if let Err(e) = host::storage_floor_set() {
        out.push_str(&format!(
            "  setting     WARNING: host settings: {e:#} (the default applies)\n"
        ));
    }
    let site = site.canonicalize().unwrap_or_else(|_| site.to_path_buf());
    let Some(room) = storage::room(&site) else {
        out.push_str("  free        not measured on this system\n");
        return out;
    };
    out.push_str(&storage_lines(room));
    let state = host::control_state_root();
    let wall = match storage::wall(&site, &state) {
        Some(Wall::Filesystem) => "the sites have a filesystem of their own",
        Some(Wall::Quota) => "a quota limits the sites' folder",
        _ => {
            "WARNING: only the engine's own check: the sites share the host's filesystem \
             without a quota (docs, \"The storage floor\")"
        }
    };
    out.push_str(&format!("  held by     {wall}\n"));
    out
}

fn storage_lines(r: engine_core::storage::Room) -> String {
    let mib = |b: u64| b >> 20;
    let mut out = format!(
        "  floor       {} MiB of {} MiB\n  free        {} MiB\n  headroom    {} MiB",
        mib(r.floor),
        mib(r.total),
        mib(r.free),
        mib(r.headroom())
    );
    if r.is_full() {
        out.push_str(" (WARNING: at the floor: site writes are refused until there is room)");
    } else if r.headroom() < r.floor {
        out.push_str(" (WARNING: less than the floor itself: make room soon)");
    }
    out.push('\n');
    out
}

const NOT_PLANNED: &str = " (WARNING: not the planned limit: run `engine host slice --write` \
                           and `systemctl daemon-reload`)";

/// The limits in force against the planned ones, and the site units that
/// run, or would start, outside the slice.
fn report(cgroups: &Path, unit_dirs: &[&Path], plan: Result<SlicePlan>) -> String {
    let mut out = format!("\nSites' slice ({SITES_SLICE}, the hosting admin's)\n");
    match &plan {
        Ok(p) => out.push_str(&format!(
            "  planned     sites at most {}; kept for the host: {}; one site at most {} MiB \
             memory\n",
            p.sites,
            p.reserve,
            p.site_memory >> 20
        )),
        Err(e) => out.push_str(&format!("  planned     host settings: {e:#}\n")),
    }
    // systemd nests by dashes: a-b.slice is inside a.slice.
    let slice = cgroups.join("hammerwright.slice").join(SITES_SLICE);
    if slice.is_dir() {
        let read = |f: &str| std::fs::read_to_string(slice.join(f)).unwrap_or_default();
        let memory = read("memory.max").trim().parse::<u64>().ok();
        let cpu = engine_core::resources::parse_cpu_max(&read("cpu.max"))
            .map(|c| (c * 100.0).round() as u64);
        let tasks = read("pids.max").trim().parse::<u64>().ok();
        let want = plan.as_ref().ok().map(|p| p.sites);
        for (name, now, want, unit) in [
            (
                "memory",
                memory.map(|m| m >> 20),
                want.map(|w| w.memory >> 20),
                " MiB",
            ),
            ("cpu", cpu, want.map(|w| w.cpu_percent), "% of a CPU"),
            ("tasks", tasks, want.map(|w| w.tasks), ""),
        ] {
            let value = now.map_or("NO LIMIT".to_string(), |n| format!("{n}{unit}"));
            out.push_str(&format!("  {name:<11} {value}"));
            // Within 1%: MemTotal and threads-max move a little with the kernel.
            let off = match (now, want) {
                (None, _) => true,
                (Some(n), Some(w)) => n.abs_diff(w) * 100 > w,
                (Some(_), None) => false,
            };
            if off {
                out.push_str(NOT_PLANNED);
            }
            out.push('\n');
        }
        // Swap has one right value, 0. A kernel without swap accounting has
        // no file, and then there is nothing to set.
        if let Ok(swap) = std::fs::read_to_string(slice.join("memory.swap.max")) {
            match swap.trim().parse::<u64>() {
                Ok(0) => out.push_str("  swap        none\n"),
                Ok(n) => out.push_str(&format!(
                    "  swap        {} MiB{NOT_PLANNED}\n",
                    n.div_ceil(1 << 20)
                )),
                Err(_) => out.push_str(&format!("  swap        NO LIMIT{NOT_PLANNED}\n")),
            }
        }
        out.push_str(&ceiling_lines(
            &slice,
            plan.as_ref().ok().map(|p| p.site_memory >> 20),
        ));
    } else {
        out.push_str("  now         not running (no site unit has started in it)\n");
    }
    let mut outside = Vec::new();
    units_outside(cgroups, &slice, 0, &mut outside);
    outside.sort();
    for unit in outside {
        out.push_str(&format!(
            "  WARNING     {unit} runs outside the slice, without its limits: install the \
             current units (deploy/systemd), `systemctl daemon-reload`, and restart it\n"
        ));
    }
    for name in SITE_UNITS {
        let found = unit_dirs
            .iter()
            .map(|d| d.join(format!("{name}.service")))
            .find_map(|p| Some((std::fs::read_to_string(&p).ok()?, p)));
        if let Some((text, path)) = found
            && !text
                .lines()
                .any(|l| l.trim() == format!("Slice={SITES_SLICE}"))
        {
            out.push_str(&format!(
                "  WARNING     {} has no Slice={SITES_SLICE}: install the current one from \
                 deploy/systemd\n",
                path.display()
            ));
        }
    }
    out
}

/// The memory ceiling of each site unit that runs in the slice. Without one
/// below the slice's limit, a runaway site gets its neighbours killed (D042).
fn ceiling_lines(slice: &Path, want: Option<u64>) -> String {
    let mut units: Vec<(String, Option<u64>)> = std::fs::read_dir(slice)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if !name.ends_with(".service") || !SITE_UNITS.iter().any(|u| name.starts_with(u)) {
                return None;
            }
            // A unit that stopped just now has no file left, and no limit to miss.
            let max = std::fs::read_to_string(e.path().join("memory.max")).ok()?;
            Some((name, max.trim().parse::<u64>().ok().map(|b| b >> 20)))
        })
        .collect();
    units.sort();
    let mut out = String::new();
    for (name, now) in units {
        let value = now.map_or("NO CEILING".to_string(), |n| format!("at most {n} MiB"));
        out.push_str(&format!("  one site    {name}: {value}"));
        match (now, want) {
            (None, _) => out.push_str(
                " (WARNING: this site can take all the sites' memory and get its neighbours \
                 killed: run `engine host slice --write` and `systemctl daemon-reload`)",
            ),
            (Some(n), Some(w)) if n.abs_diff(w) * 100 > w => out.push_str(NOT_PLANNED),
            _ => {}
        }
        out.push('\n');
    }
    out
}

fn units_outside(dir: &Path, slice: &Path, depth: usize, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) || e.path() == slice {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".service") {
            if SITE_UNITS.iter().any(|u| name.starts_with(u)) {
                out.push(name);
            }
        } else if name.ends_with(".slice") && depth < 8 {
            units_outside(&e.path(), slice, depth + 1, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::host::Share;

    fn plan() -> SlicePlan {
        let share = |mib: u64, cpu_percent, tasks| Share {
            memory: mib << 20,
            cpu_percent,
            tasks,
        };
        SlicePlan {
            host: share(8000, 400, 32_768),
            reserve: share(1000, 40, 4096),
            sites: share(7000, 360, 28_672),
            site_memory: 5250 << 20,
            protected: 3500 << 20,
        }
    }

    #[test]
    fn doctor_compares_the_slice_with_the_plan_and_finds_units_outside() {
        let t = tempfile::tempdir().unwrap();
        let (cg, units) = (t.path().join("cg"), t.path().join("units"));
        std::fs::create_dir_all(&units).unwrap();
        let slice = cg.join("hammerwright.slice/hammerwright-sites.slice");
        let r = || report(&cg, &[&units], Ok(plan()));
        assert!(r().contains("not running"), "{}", r());
        assert!(!r().contains("WARNING"), "{}", r());

        std::fs::create_dir_all(slice.join("hammerwright-site@blog.service")).unwrap();
        std::fs::create_dir_all(cg.join("system.slice/hammerwright-control-room.service")).unwrap();
        let set = |f: &str, v: &str| std::fs::write(slice.join(f), v).unwrap();
        set("memory.max", &format!("{}\n", 7000u64 << 20));
        set("cpu.max", "360000 100000\n");
        set("pids.max", "28672\n");
        assert!(r().contains("7000 MiB\n"), "{}", r());
        assert!(!r().contains("WARNING"), "{}", r());
        set("pids.max", "28600\n");
        assert!(!r().contains("WARNING"), "{}", r());

        // No swap accounting: no file, nothing to say.
        assert!(!r().contains("swap"), "{}", r());
        set("memory.swap.max", "0\n");
        assert!(r().contains("swap        none\n"), "{}", r());
        assert!(!r().contains("WARNING"), "{}", r());
        set("memory.swap.max", "max\n");
        assert!(r().contains("swap        NO LIMIT (WARNING"), "{}", r());
        assert_eq!(r().matches("WARNING").count(), 1, "{}", r());
        set("memory.swap.max", "1073741824\n");
        assert!(r().contains("swap        1024 MiB (WARNING"), "{}", r());
        set("memory.swap.max", "0\n");

        set("cpu.max", "max 100000\n");
        assert!(r().contains("NO LIMIT (WARNING"), "{}", r());
        set("pids.max", "100\n");
        assert_eq!(r().matches("WARNING").count(), 2, "{}", r());

        // Each running site unit against its own ceiling.
        set("cpu.max", "360000 100000\n");
        set("pids.max", "28672\n");
        assert!(!r().contains("one site    "), "{}", r());
        assert!(r().contains("one site at most 5250 MiB"), "{}", r());
        let site = "hammerwright-site@blog.service/memory.max";
        set(site, &format!("{}\n", 5250u64 << 20));
        assert!(
            r().contains("one site    hammerwright-site@blog.service: at most 5250 MiB\n"),
            "{}",
            r()
        );
        assert!(!r().contains("WARNING"), "{}", r());
        set(site, &format!("{}\n", 7000u64 << 20));
        assert!(r().contains("at most 7000 MiB (WARNING: not"), "{}", r());
        set(site, "max\n");
        assert!(
            r().contains("hammerwright-site@blog.service: NO CEILING (WARNING"),
            "{}",
            r()
        );
        assert_eq!(r().matches("WARNING").count(), 1, "{}", r());

        std::fs::create_dir_all(
            cg.join("system.slice/system-hammerwright\\x2dpg.slice/hammerwright-pg@shop.service"),
        )
        .unwrap();
        assert!(
            r().contains("hammerwright-pg@shop.service runs outside"),
            "{}",
            r()
        );

        let unit = units.join("hammerwright-site@.service");
        std::fs::write(&unit, "[Service]\n# Slice=hammerwright-sites.slice\n").unwrap();
        assert!(r().contains("@.service has no Slice="), "{}", r());
        std::fs::write(&unit, "[Service]\nSlice=hammerwright-sites.slice\n").unwrap();
        assert!(!r().contains("has no Slice="), "{}", r());
    }

    #[test]
    fn doctor_shows_the_floor_and_warns_near_it() {
        let lines = |free: u64| {
            storage_lines(engine_core::storage::Room {
                free: free << 20,
                total: 10_000 << 20,
                floor: 512 << 20,
            })
        };
        assert!(lines(5000).contains("floor       512 MiB of 10000 MiB\n"));
        assert!(lines(5000).contains("headroom    4488 MiB\n"));
        assert!(lines(700).contains("make room soon"));
        assert!(lines(100).contains("headroom    0 MiB (WARNING: at the floor"));
    }

    #[test]
    fn the_drop_ins_are_written_where_systemd_reads_them() {
        let t = tempfile::tempdir().unwrap();
        let files = plan().drop_ins();
        for _ in 0..2 {
            for (file, text) in &files {
                let p = write_drop_in(t.path(), file, text).unwrap();
                assert_eq!(p, t.path().join(file));
                assert_eq!(&std::fs::read_to_string(&p).unwrap(), text);
            }
        }
        let read = |f: &str| std::fs::read_to_string(t.path().join(f)).unwrap();
        assert!(read("hammerwright-sites.slice.d/50-reserve.conf").contains("\nMemoryMax=7000M\n"));
        assert!(read("hammerwright.slice.d/50-reserve.conf").contains("\nMemoryLow=3500M\n"));
        for unit in SITE_UNITS {
            let dir = format!("{unit}.service.d");
            assert!(read(&format!("{dir}/50-ceiling.conf")).contains("\nMemoryMax=5250M\n"));
            // Nothing half-written stays.
            assert_eq!(std::fs::read_dir(t.path().join(dir)).unwrap().count(), 1);
        }
    }

    #[test]
    fn the_supervisor_user_is_a_system_user_in_no_other_group() {
        let good = "root:x:0:0::/root:/bin/bash\n\
            hammerwright-supervisor:x:991:991::/nonexistent:/usr/sbin/nologin\n";
        let groups = "root:x:0:\nsudo:x:27:alice\nhammerwright-supervisor:x:991:\n";
        assert!(supervisor_user_warnings(good, groups, true).is_empty());
        // Not made yet: only a warning when its unit is installed.
        assert!(
            supervisor_user_warnings("root:x:0:0::/root:/bin/bash\n", groups, false).is_empty()
        );
        let w = supervisor_user_warnings("root:x:0:0::/root:/bin/bash\n", groups, true);
        assert!(w[0].contains("engine host supervisor-user"), "{w:?}");
        // A login shell, a user uid, a wide group, a site's group.
        let bad = "hammerwright-supervisor:x:1001:27::/home/s:/bin/bash\n";
        let groups = "sudo:x:27:\nhammerwright-blog:x:990:hammerwright-supervisor\n";
        let w = supervisor_user_warnings(bad, groups, true);
        assert_eq!(w.len(), 4, "{w:?}");
        assert!(w.iter().any(|w| w.contains("not a system uid")));
        assert!(w.iter().any(|w| w.contains("login shell /bin/bash")));
        assert!(w.iter().any(|w| w.contains("primary group is sudo")));
        assert!(
            w.iter()
                .any(|w| w.contains("in the group hammerwright-blog"))
        );
    }
}
