//! The control room's host user and its narrow privileges (D022).
//!
//! The room runs as the system user `hammerwright-control`, never root. It
//! reads each site's key and reaches its socket as a member of the site's
//! group (the group that owns the site folder; in shared-user mode, D006,
//! the one shared group). What it may do as root is the fixed list in
//! [`Privileged`], written by the installer as the sudoers drop-in
//! [`SUDOERS`] (NOPASSWD, exact paths and arguments, nothing else) and
//! checked by `engine doctor`. Every privileged call is written to the
//! room's audit log before it runs and again with its outcome.
//! WireGuard needs `CAP_NET_ADMIN`, which the unit grants as an ambient
//! capability instead of sudo.

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context as _, Result, bail};

use super::sites::SiteEntry;
use super::store::Store;
use crate::sysuser::{NOLOGIN, USERADD, group_file, groups, host, is_root, passwd_entry};

/// The room's host user, and its own group of the same name.
pub const USER: &str = "hammerwright-control";
/// The sudoers drop-in the installer writes.
pub const SUDOERS: &str = "/etc/sudoers.d/hammerwright-control";
/// Groups that grant general root: never the room's.
pub const WIDE_GROUPS: &[&str] = &["sudo", "wheel", "admin", "root"];

const SUDO: &str = "/usr/bin/sudo";
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const VISUDO: &str = "/usr/sbin/visudo";
const GPASSWD: &str = "/usr/bin/gpasswd";
/// smartmontools' reader; the room's SMART scan needs root for the
/// disk's pass-through commands.
pub const SMARTCTL: &str = "/usr/sbin/smartctl";

/// Every command the room may run as root. This is the one list: the
/// drop-in, the doctor's check and [`run`] all come from it; a new lever
/// that needs root adds a variant here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Privileged {
    /// Start a stopped site's server.
    StartSite(String),
    /// Restart a site's server.
    RestartSite(String),
    /// Read one disk's SMART health, attributes and identity as JSON
    /// (`/dev/<name>`, a whole disk from /sys/block; read-only).
    Smart(String),
}

impl Privileged {
    /// The commands allowed for one site (its name is checked by
    /// `site add`: letters, digits, - and _ only, nothing sudoers reads).
    pub fn for_site(name: &str) -> Vec<Privileged> {
        vec![
            Privileged::StartSite(name.to_string()),
            Privileged::RestartSite(name.to_string()),
        ]
    }

    /// The exact command line, fixed path first.
    pub fn argv(&self) -> Vec<String> {
        let (verb, site) = match self {
            Privileged::StartSite(s) => ("start", s),
            Privileged::RestartSite(s) => ("restart", s),
            Privileged::Smart(disk) => {
                return [
                    SMARTCTL,
                    "--json=c",
                    "-H",
                    "-A",
                    "-i",
                    &format!("/dev/{disk}"),
                ]
                .map(String::from)
                .to_vec();
            }
        };
        vec![
            SYSTEMCTL.to_string(),
            verb.to_string(),
            format!("hammerwright-site@{site}.service"),
        ]
    }

    fn rule(&self) -> String {
        format!("{USER} ALL=(root) NOPASSWD: {}", self.argv().join(" "))
    }
}

/// The drop-in for these sites, as the installer writes it.
pub fn sudoers<S: AsRef<str>, D: AsRef<str>>(sites: &[S], disks: &[D]) -> String {
    let mut t = String::from(
        "# Written by `engine control-room install` (DECISIONS.md, D022).\n\
         # The control room's exact privileged commands; `engine doctor`\n\
         # warns if this file says anything else. Do not edit.\n",
    );
    for s in sites {
        for p in Privileged::for_site(s.as_ref()) {
            t.push_str(&p.rule());
            t.push('\n');
        }
    }
    for d in disks {
        t.push_str(&Privileged::Smart(d.as_ref().to_string()).rule());
        t.push('\n');
    }
    t
}

/// A name a disk may have in /sys/block and in the drop-in: letters and
/// digits only (`sda`, `nvme0n1`, `vda`), nothing sudoers reads.
pub fn disk_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// This host's whole disks: /sys/block entries backed by a device
/// (no loop, ram, zram, device-mapper or md), in name order.
pub fn disks() -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir("/sys/block")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("device").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| disk_name_ok(n))
        .collect();
    out.sort();
    out
}

/// The lines of a sudoers file that say something (`#include` is a
/// directive, not a comment).
fn rules(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && (!l.starts_with('#') || l.starts_with("#include")))
        .collect()
}

/// Whether `line` is one of the room's own rules for some site or disk.
fn permitted(line: &str) -> bool {
    if let Some(disk) = line.rsplit_once(" /dev/").map(|(_, d)| d)
        && disk_name_ok(disk)
        && Privileged::Smart(disk.to_string()).rule() == line
    {
        return true;
    }
    let name = line
        .rsplit_once("hammerwright-site@")
        .and_then(|(_, r)| r.strip_suffix(".service"))
        .unwrap_or("");
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && Privileged::for_site(name).iter().any(|p| p.rule() == line)
}

/// What is wrong with a drop-in: every rule beyond the room's list, and,
/// when the room's sites are known, every rule of the list it lacks.
pub fn check_sudoers<S: AsRef<str>, D: AsRef<str>>(
    text: &str,
    sites: Option<&[S]>,
    disks: &[D],
) -> Vec<String> {
    let have = rules(text);
    let mut out = Vec::new();
    match sites {
        Some(sites) => {
            let want = sudoers(sites, disks);
            let want = rules(&want);
            for l in &have {
                if !want.contains(l) {
                    out.push(format!("{SUDOERS} is wider than the room's list: {l}"));
                }
            }
            for l in &want {
                if !have.contains(l) {
                    out.push(format!(
                        "{SUDOERS} lacks a rule of the room's list (run `engine control-room install`): {l}"
                    ));
                }
            }
        }
        None => {
            for l in have.iter().filter(|l| !permitted(l)) {
                out.push(format!("{SUDOERS} is wider than the room's list: {l}"));
            }
        }
    }
    out
}

// ----- the host's user and group files ---------------------------------------------

/// A group's id, from /etc/group (the installer makes the room's group
/// there with `useradd --system`).
pub fn group_id(name: &str) -> Option<u32> {
    groups(&group_file())
        .into_iter()
        .find_map(|(n, g, _)| (n == name).then_some(g))
}

fn group_name(gid: u32) -> Option<String> {
    groups(&group_file())
        .into_iter()
        .find_map(|(n, g, _)| (g == gid).then(|| n.to_string()))
}

fn is_member(group: &str) -> bool {
    groups(&group_file())
        .into_iter()
        .any(|(n, _, m)| n == group && m.contains(&USER))
}

/// The general-root groups a user is in (by membership or as its
/// primary group).
pub fn wide_groups(user: &str, group_text: &str, primary: Option<u32>) -> Vec<String> {
    groups(group_text)
        .into_iter()
        .filter(|(n, g, m)| WIDE_GROUPS.contains(n) && (m.contains(&user) || primary == Some(*g)))
        .map(|(n, _, _)| n.to_string())
        .collect()
}

/// The group that owns a site folder: the site's own (`hammerwright-<id>`),
/// or the shared group in shared-user mode (D006).
fn site_group(s: &SiteEntry) -> Result<Option<String>> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(&s.path).with_context(|| format!("{}", s.path.display()))?;
    let gid = meta.gid();
    if !owners_group(
        meta.uid(),
        gid,
        &std::fs::read_to_string("/etc/passwd").unwrap_or_default(),
    ) {
        eprintln!(
            "warning: {}'s group is not its owner's own group; the room is never added to it",
            s.path.display()
        );
        return Ok(None);
    }
    if gid == 0 {
        eprintln!(
            "warning: {} belongs to the root group; the room is never added to it",
            s.path.display()
        );
        return Ok(None);
    }
    let name = group_name(gid);
    if name.as_deref().is_some_and(|n| WIDE_GROUPS.contains(&n)) {
        eprintln!(
            "warning: {} belongs to a general-root group; the room is never added to it",
            s.path.display()
        );
        return Ok(None);
    }
    Ok(name)
}

/// Whether `gid` is the primary group of the (non-root) user `uid`: a
/// site's folder belongs to its user's own group (`hammerwright-<id>`, or
/// the shared user's in shared mode, D006). The room's config is the
/// room's to write, so a site's path alone never earns it a group.
fn owners_group(uid: u32, gid: u32, passwd_text: &str) -> bool {
    uid != 0
        && passwd_text.lines().any(|l| {
            let f: Vec<&str> = l.split(':').collect();
            f.len() > 3 && f[2].parse() == Ok(uid) && f[3].parse() == Ok(gid)
        })
}

// ----- install and keep current -----------------------------------------------------

/// Make the room's user (no login shell, its home the state folder it
/// owns), add it to every site's group, write the drop-in and hand it the
/// state folder. Root only; safe to run again.
pub fn install(state: &Path, sites: &[SiteEntry]) -> Result<()> {
    if !is_root() {
        bail!(
            "`engine control-room install` makes a system user and a sudoers file: run it as root"
        );
    }
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(state)
        .with_context(|| format!("creating {}", state.display()))?;
    if passwd_entry(USER).is_none() {
        let home = state.to_string_lossy();
        host(
            USERADD,
            &[
                "--system",
                "--user-group",
                "--no-create-home",
                "--home-dir",
                &home,
                "--shell",
                NOLOGIN,
                USER,
            ],
        )?;
        println!("Made the system user {USER}.");
    }
    for s in sites {
        join(s)?;
    }
    write_sudoers(sites)?;
    hand_over(state)?;
    let wide = wide_groups(USER, &group_file(), passwd_entry(USER).map(|p| p.1));
    if !wide.is_empty() {
        eprintln!(
            "warning: {USER} is in {}: take it out (`gpasswd -d {USER} <group>`); the room needs only {SUDOERS}",
            wide.join(", ")
        );
    }
    Ok(())
}

fn join(s: &SiteEntry) -> Result<()> {
    if let Some(g) = site_group(s)?
        && !is_member(&g)
    {
        host(GPASSWD, &["-a", USER, &g])?;
        println!("Added {USER} to the group {g} (site {}).", s.name);
    }
    Ok(())
}

/// After `site add` / `site remove`: the room joins the new site's group,
/// leaves a removed site's group unless another site still uses it (the
/// shared group, D006), and the drop-in follows the list. As root, with
/// the room's user made; otherwise says what to run. The room picks up a
/// new group when it restarts.
pub fn sites_changed(
    added: Option<&SiteEntry>,
    removed: Option<&SiteEntry>,
    now: &[SiteEntry],
) -> Result<()> {
    if !is_root() || passwd_entry(USER).is_none() {
        println!("Then, as root: `engine control-room install` (the room's groups and {SUDOERS}).");
        return Ok(());
    }
    if let Some(s) = added {
        join(s)?;
    }
    if let Some(s) = removed
        && let Ok(Some(g)) = site_group(s)
    {
        let still = now
            .iter()
            .any(|o| site_group(o).ok().flatten().as_deref() == Some(g.as_str()));
        if !still && is_member(&g) {
            host(GPASSWD, &["-d", USER, &g])?;
            println!("Took {USER} out of the group {g}.");
        }
    }
    write_sudoers(now)?;
    println!("Restart the room to use the new groups: systemctl restart hammerwright-control-room");
    Ok(())
}

/// Write the drop-in beside (sudo ignores names with a dot), check it with
/// `visudo -c`, then rename it into place.
fn write_sudoers(sites: &[SiteEntry]) -> Result<()> {
    use std::io::Write as _;
    if let Some(s) = sites.iter().find(|s| !super::sites::name_ok(&s.name)) {
        bail!(
            "site {:?}: not a site's name; the drop-in is not written",
            s.name
        );
    }
    let names: Vec<&str> = sites.iter().map(|s| s.name.as_str()).collect();
    let text = sudoers(&names, &disks());
    let tmp = Path::new("/etc/sudoers.d/.hammerwright-control.new");
    {
        let mut o = std::fs::OpenOptions::new();
        o.create(true).write(true).truncate(true);
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o440);
        let mut f = o.open(tmp).with_context(|| format!("{}", tmp.display()))?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    let tmp_s = tmp.to_string_lossy();
    if let Err(e) = host(VISUDO, &["-c", "-q", "-f", &tmp_s]) {
        let _ = std::fs::remove_file(tmp);
        return Err(e.context("the drop-in did not pass visudo -c; nothing changed"));
    }
    std::fs::rename(tmp, SUDOERS)?;
    println!("Wrote {SUDOERS} ({} rules).", rules(&text).len());
    Ok(())
}

/// Give the state folder (0700) and everything in it to the room's user,
/// after a root shell changed it. Nothing when not root or before install.
pub fn hand_over(state: &Path) -> Result<()> {
    if !is_root() {
        return Ok(());
    }
    let Some((uid, gid)) = passwd_entry(USER) else {
        return Ok(());
    };
    fn walk(p: &Path, uid: u32, gid: u32) -> Result<()> {
        std::os::unix::fs::lchown(p, Some(uid), Some(gid))
            .with_context(|| format!("chown {}", p.display()))?;
        if std::fs::symlink_metadata(p)?.is_dir() {
            for e in std::fs::read_dir(p)? {
                walk(&e?.path(), uid, gid)?;
            }
        }
        Ok(())
    }
    walk(state, uid, gid)?;
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(state, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

// ----- running one -------------------------------------------------------------------

/// Run one privileged command through `sudo -n`, audited before it runs
/// (no entry, no call) and again with its outcome. Blocking: call it from
/// `spawn_blocking`.
pub fn run(store: &Store, actor: &str, cmd: &Privileged) -> Result<String> {
    run_with(store, actor, SUDO, &["-n", "--"], cmd, |c| c == 0).map(|(said, _)| said)
}

/// [`run`] for a reader whose exit status is a bit mask: `ok` says which
/// statuses mean it ran (smartctl sets bits for what it found); its
/// standard output comes back.
pub fn read(store: &Store, actor: &str, cmd: &Privileged, ok: fn(i32) -> bool) -> Result<Vec<u8>> {
    run_with(store, actor, SUDO, &["-n", "--"], cmd, ok).map(|(_, out)| out)
}

fn run_with(
    store: &Store,
    actor: &str,
    program: &str,
    pre: &[&str],
    cmd: &Privileged,
    ok: fn(i32) -> bool,
) -> Result<(String, Vec<u8>)> {
    let line = cmd.argv().join(" ");
    store
        .audit(actor, "privileged", &line)
        .context("not run: the audit log could not be written")?;
    let out = Command::new(program)
        .args(pre)
        .args(cmd.argv())
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {program}"));
    let (good, said) = match &out {
        Ok(o) => (
            o.status.code().is_some_and(ok),
            format!(
                "{}: {}",
                o.status,
                String::from_utf8_lossy(&o.stderr).trim()
            ),
        ),
        Err(e) => (false, format!("{e:#}")),
    };
    let said: String = said.chars().take(300).collect();
    store.audit_or_alert(
        actor,
        if good {
            "privileged done"
        } else {
            "privileged failed"
        },
        &format!("{line}: {said}"),
    );
    if !good {
        bail!("{line}: {said}");
    }
    Ok((said, out.map(|o| o.stdout).unwrap_or_default()))
}

/// `engine doctor`'s lines for the room's host user, or nothing when the
/// room is not installed on this host.
pub fn doctor_report(state: &Path) -> String {
    let user = passwd_entry(USER);
    let dropin = std::fs::read_to_string(SUDOERS);
    let absent = matches!(&dropin, Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    if user.is_none() && absent {
        return String::new();
    }
    let mut out = String::from("\nControl room host user (D022)\n");
    let mut warn = |w: String| out.push_str(&format!("  warning: {w}\n"));
    if user.is_none() {
        warn(format!("{SUDOERS} exists but the user {USER} does not"));
    }
    for g in wide_groups(USER, &group_file(), user.map(|u| u.1)) {
        warn(format!(
            "{USER} is in the general-root group {g}; it needs only {SUDOERS}"
        ));
    }
    match dropin {
        Ok(text) => {
            let sites = super::CapsuleConfig::load(state)
                .ok()
                .map(|c| c.sites.into_iter().map(|s| s.name).collect::<Vec<_>>());
            for w in check_sudoers(&text, sites.as_deref(), &disks()) {
                warn(w);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => warn(format!(
            "{SUDOERS} is missing: run `engine control-room install`"
        )),
        Err(_) => out.push_str(&format!(
            "  {SUDOERS} is not readable here; run `engine doctor` as root to check it\n"
        )),
    }
    if !out.contains("warning:") {
        out.push_str("  ok: no general-root group; the drop-in is the room's list\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The room joins a site folder's group only when it is the folder
    /// owner's own primary group, never root's or a service's.
    #[test]
    fn the_room_joins_only_a_site_user_s_own_group() {
        let passwd = "root:x:0:0::/root:/bin/sh\n\
                      hammerwright-blog:x:990:990::/:/usr/sbin/nologin\n\
                      postgres:x:120:126::/var/lib/postgresql:/bin/sh\n";
        assert!(owners_group(990, 990, passwd));
        assert!(!owners_group(0, 0, passwd), "root's");
        assert!(
            !owners_group(0, 998, passwd),
            "root-owned, another group (docker)"
        );
        assert!(
            !owners_group(990, 42, passwd),
            "the owner's, but not its group (shadow)"
        );
        assert!(!owners_group(500, 500, passwd), "no such user");
    }

    /// A name a hand-edited config smuggles in never reaches the drop-in.
    #[test]
    fn a_bad_site_name_never_reaches_the_drop_in() {
        let bad = SiteEntry {
            organisation: None,
            name: "x.service, /bin/sh".into(),
            path: "/srv/x".into(),
        };
        let e = write_sudoers(&[bad]).unwrap_err();
        assert!(e.to_string().contains("not a site's name"), "{e:#}");
    }

    #[test]
    fn the_drop_in_is_the_list_and_nothing_else() {
        let t = sudoers(&["blog", "shop"], &["sda", "nvme0n1"]);
        assert_eq!(rules(&t).len(), 6);
        assert!(t.contains(
            "hammerwright-control ALL=(root) NOPASSWD: /usr/sbin/smartctl --json=c -H -A -i /dev/nvme0n1\n"
        ));
        assert!(t.contains(
            "hammerwright-control ALL=(root) NOPASSWD: /usr/bin/systemctl start hammerwright-site@blog.service\n"
        ));
        assert!(check_sudoers(&t, Some(&["blog", "shop"]), &["sda", "nvme0n1"]).is_empty());
        assert!(check_sudoers(&t, None::<&[&str]>, &[""; 0]).is_empty());
        // A removed site's rules left behind, a site's rule missing.
        let disks = ["sda", "nvme0n1"];
        assert_eq!(check_sudoers(&t, Some(&["blog"]), &disks).len(), 2);
        assert_eq!(
            check_sudoers(&t, Some(&["blog", "shop", "wiki"]), &disks).len(),
            2
        );
        // A disk gone from the host, one added.
        assert_eq!(
            check_sudoers(&t, Some(&["blog", "shop"]), &["sda", "sdb"]).len(),
            2
        );
    }

    #[test]
    fn the_doctor_flags_a_widened_drop_in() {
        let base = sudoers(&["blog"], &["sda"]);
        for wider in [
            "hammerwright-control ALL=(ALL) NOPASSWD: ALL",
            "hammerwright-control ALL=(root) NOPASSWD: /usr/bin/systemctl start hammerwright-site@*.service",
            "hammerwright-control ALL=(root) NOPASSWD: /usr/bin/systemctl",
            "hammerwright-control ALL=(root) NOPASSWD: /usr/bin/systemctl stop hammerwright-site@blog.service",
            "#includedir /etc/elsewhere",
            "Defaults:hammerwright-control !authenticate",
            "hammerwright-control ALL=(root) NOPASSWD: /usr/sbin/smartctl",
            "hammerwright-control ALL=(root) NOPASSWD: /usr/sbin/smartctl --json=c -H -A -i /dev/sd*",
            "hammerwright-control ALL=(root) NOPASSWD: /usr/sbin/smartctl -s off /dev/sda",
            "hammerwright-control ALL=(root) NOPASSWD: /usr/sbin/smartctl --json=c -H -A -i /dev/../etc",
        ] {
            let t = format!("{base}{wider}\n");
            for w in [
                check_sudoers(&t, Some(&["blog"]), &["sda"]),
                check_sudoers(&t, None::<&[&str]>, &[""; 0]),
            ] {
                assert_eq!(w.len(), 1, "{wider}: {w:?}");
                assert!(w[0].contains("wider"), "{w:?}");
            }
        }
    }

    #[test]
    fn general_root_groups_are_found() {
        let g = "root:x:0:\nsudo:x:27:alice,hammerwright-control\nwheel:x:10:\nhammerwright-blog:x:990:hammerwright-control\n";
        assert_eq!(wide_groups(USER, g, Some(989)), vec!["sudo".to_string()]);
        assert_eq!(
            wide_groups(USER, g, Some(10)),
            vec!["sudo".to_string(), "wheel".to_string()]
        );
        assert!(
            wide_groups(
                USER,
                "hammerwright-blog:x:990:hammerwright-control\n",
                Some(989)
            )
            .is_empty()
        );
    }

    #[test]
    fn each_privileged_call_is_audited_before_and_after() {
        let d = tempfile::tempdir().unwrap();
        let state = d.path().join("room");
        let s = Store::open(&state).unwrap();
        let c = Privileged::StartSite("blog".into());
        run_with(&s, "ana", "/bin/sh", &["-c", "exit 0"], &c, |c| c == 0).unwrap();
        assert!(run_with(&s, "ana", "/bin/sh", &["-c", "exit 3"], &c, |c| c == 0).is_err());
        let log = std::fs::read_to_string(state.join("audit.jsonl")).unwrap();
        let actions: Vec<String> = log
            .lines()
            .map(|l| {
                serde_json::from_str::<serde_json::Value>(l).unwrap()["action"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            actions,
            [
                "privileged",
                "privileged done",
                "privileged",
                "privileged failed"
            ]
        );
        assert!(log.contains("/usr/bin/systemctl start hammerwright-site@blog.service"));
    }
}
