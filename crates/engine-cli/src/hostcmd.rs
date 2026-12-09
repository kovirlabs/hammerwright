//! `engine host`: settings of the whole host, not of one site.
//!
//! `slice` turns the host's reserve (`engine_core::host`, `[reserve]` in
//! the host file) into the limits of `hammerwright-sites.slice`, the slice
//! every site unit runs in, and `engine doctor` compares them with what the
//! kernel enforces now (DECISIONS.md, "The sites' slice and the host
//! reserve").

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;
use engine_core::host::{self, SITES_SLICE, SlicePlan};

const CGROUP_ROOT: &str = "/sys/fs/cgroup";
/// Where systemd looks for units, first match wins.
const UNIT_DIRS: &[&str] = &[
    "/etc/systemd/system",
    "/run/systemd/system",
    "/usr/local/lib/systemd/system",
    "/usr/lib/systemd/system",
];
/// The site units, as template names (`deploy/systemd`).
const SITE_UNITS: &[&str] = &[
    "hammerwright-site@",
    "hammerwright-migrate@",
    "hammerwright-wake@",
    "hammerwright-pg@",
];

#[derive(Subcommand)]
pub enum HostCmd {
    /// Print the systemd drop-in for hammerwright-sites.slice: the most
    /// memory, CPU and tasks all sites may use together, which is this
    /// machine minus the reserve for the OS and the control room
    /// ([reserve] in /etc/hammerwright/host.toml, else computed).
    Slice {
        /// Write the drop-in under FOLDER instead of printing it.
        #[arg(
            long,
            value_name = "FOLDER",
            num_args = 0..=1,
            default_missing_value = "/etc/systemd/system"
        )]
        write: Option<PathBuf>,
    },
}

pub fn run(cmd: HostCmd) -> Result<()> {
    match cmd {
        HostCmd::Slice { write } => {
            let text = host::slice_plan()?.drop_in();
            let Some(folder) = write else {
                print!("{text}");
                return Ok(());
            };
            let path = write_drop_in(&folder, &text)?;
            println!(
                "Wrote {}.\nApply it with `systemctl daemon-reload`, then check it with \
                 `engine doctor`.",
                path.display()
            );
        }
    }
    Ok(())
}

/// Written beside the target and renamed, so systemd never reads half.
fn write_drop_in(folder: &Path, text: &str) -> Result<PathBuf> {
    let dir = folder.join(format!("{SITES_SLICE}.d"));
    let path = dir.join("50-reserve.conf");
    let tmp = dir.join(".50-reserve.conf.new");
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&tmp, text))
        .and_then(|()| std::fs::rename(&tmp, &path))
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

pub(crate) fn doctor_report() -> String {
    let units: Vec<&Path> = UNIT_DIRS.iter().map(Path::new).collect();
    report(Path::new(CGROUP_ROOT), &units, host::slice_plan())
}

/// The limits in force against the planned ones, and the site units that
/// run, or would start, outside the slice.
fn report(cgroups: &Path, unit_dirs: &[&Path], plan: Result<SlicePlan>) -> String {
    let mut out = format!("\nSites' slice ({SITES_SLICE}, the hosting admin's)\n");
    match &plan {
        Ok(p) => out.push_str(&format!(
            "  planned     sites at most {}; kept for the host: {}\n",
            p.sites, p.reserve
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
                out.push_str(
                    " (WARNING: not the planned limit: run `engine host slice --write` and \
                     `systemctl daemon-reload`)",
                );
            }
            out.push('\n');
        }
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

        set("cpu.max", "max 100000\n");
        assert!(r().contains("NO LIMIT (WARNING"), "{}", r());
        set("pids.max", "100\n");
        assert_eq!(r().matches("WARNING").count(), 2, "{}", r());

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
    fn the_drop_in_is_written_where_systemd_reads_it() {
        let t = tempfile::tempdir().unwrap();
        for _ in 0..2 {
            let p = write_drop_in(t.path(), &plan().drop_in()).unwrap();
            assert_eq!(
                p,
                t.path().join("hammerwright-sites.slice.d/50-reserve.conf")
            );
            assert!(
                std::fs::read_to_string(&p)
                    .unwrap()
                    .contains("\nMemoryMax=7000M\n")
            );
        }
        assert_eq!(
            std::fs::read_dir(t.path().join("hammerwright-sites.slice.d"))
                .unwrap()
                .count(),
            1
        );
    }
}
