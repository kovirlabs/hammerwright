//! The host's user and group files, and making a system user: shared by
//! the control room's installer (D022) and the supervisor's (D011).

use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};

pub(crate) const USERADD: &str = "/usr/sbin/useradd";
pub(crate) const NOLOGIN: &str = "/usr/sbin/nologin";

/// (uid, gid) of a user in /etc/passwd.
pub(crate) fn passwd_entry(name: &str) -> Option<(u32, u32)> {
    let t = std::fs::read_to_string("/etc/passwd").ok()?;
    t.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() > 3 && f[0] == name).then(|| Some((f[2].parse().ok()?, f[3].parse().ok()?)))?
    })
}

/// (name, gid, members) of each group in a group file's text.
pub(crate) fn groups(text: &str) -> Vec<(&str, u32, Vec<&str>)> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() < 4 {
                return None;
            }
            let members = f[3].split(',').filter(|m| !m.is_empty()).collect();
            Some((f[0], f[2].parse().ok()?, members))
        })
        .collect()
}

pub(crate) fn group_file() -> String {
    std::fs::read_to_string("/etc/group").unwrap_or_default()
}

pub(crate) fn is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Uid:"))
                .and_then(|r| r.split_whitespace().nth(1).map(|e| e == "0"))
        })
        .unwrap_or(false)
}

/// Run a host program; its failure is an error.
pub(crate) fn host(program: &str, args: &[&str]) -> Result<()> {
    let st = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("running {program}"))?;
    if !st.success() {
        bail!("{program} {} failed: {st}", args.join(" "));
    }
    Ok(())
}
