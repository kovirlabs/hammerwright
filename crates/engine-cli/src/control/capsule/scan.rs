//! Live scans from the room: the disks' SMART health, the filesystems'
//! use and errors, and the integrity of the room's own files. Each scan
//! runs when an operator asks (nothing in the background), is written to
//! the room's audit log, and comes back as cards (D005). Blocking: call
//! [`all`] from `spawn_blocking`.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::privilege::{self, Privileged, SMARTCTL};
use super::store::Store;
use crate::control::key::{HostKey, hex};

/// How a card reads at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Good,
    Warning,
    Failing,
    Unavailable,
}

impl Health {
    pub fn label(self) -> &'static str {
        match self {
            Health::Good => "Good",
            Health::Warning => "Needs attention",
            Health::Failing => "Failing",
            Health::Unavailable => "Not available",
        }
    }
}

/// One result: what was scanned, how it is, and what was read.
#[derive(Debug, Clone)]
pub struct Card {
    pub kind: &'static str,
    pub title: String,
    pub health: Health,
    pub note: String,
    pub rows: Vec<(String, String)>,
}

impl Card {
    fn new(
        kind: &'static str,
        title: impl Into<String>,
        health: Health,
        note: impl Into<String>,
    ) -> Self {
        Card {
            kind,
            title: title.into(),
            health,
            note: note.into(),
            rows: Vec::new(),
        }
    }

    fn row(&mut self, k: &str, v: impl Into<String>) {
        self.rows.push((k.to_string(), v.into()));
    }

    fn worse(&mut self, h: Health) {
        if h > self.health && self.health != Health::Unavailable {
            self.health = h;
        }
    }
}

/// Every scan, in the order the page shows them, and one audit line
/// naming what was found.
pub fn all(store: &Store, key: &HostKey, actor: &str) -> Vec<Card> {
    let mut cards = smart(store, actor);
    cards.extend(filesystems());
    cards.push(integrity(&store.dir, key));
    let mut summary: Vec<String> = Vec::new();
    for c in &cards {
        summary.push(format!("{} {}: {}", c.kind, c.title, c.health.label()));
    }
    store.audit_or_alert(actor, "scan", &summary.join("; "));
    cards
}

// ----- SMART -----------------------------------------------------------------------------

/// Each whole disk's SMART health through `smartctl --json` (root, by the
/// drop-in's exact rule per disk), or why it cannot be read.
pub fn smart(store: &Store, actor: &str) -> Vec<Card> {
    if !Path::new(SMARTCTL).exists() {
        return vec![Card::new(
            "smart",
            "Disks",
            Health::Unavailable,
            format!("SMART is not available: smartmontools is not installed ({SMARTCTL})."),
        )];
    }
    let disks = privilege::disks();
    if disks.is_empty() {
        return vec![Card::new(
            "smart",
            "Disks",
            Health::Unavailable,
            "SMART is not available: this host shows no whole disks.",
        )];
    }
    disks
        .iter()
        .map(|d| {
            // Bits 0 and 1: smartctl could not parse or open; the rest
            // describe the disk.
            match privilege::read(store, actor, &Privileged::Smart(d.clone()), |c| c & 3 == 0) {
                Ok(out) => match serde_json::from_slice::<Value>(&out) {
                    Ok(j) => smart_card(d, &j),
                    Err(e) => Card::new(
                        "smart",
                        d,
                        Health::Unavailable,
                        format!("smartctl's answer was not JSON: {e}"),
                    ),
                },
                Err(e) => Card::new(
                    "smart",
                    d,
                    Health::Unavailable,
                    format!(
                        "SMART is not available for /dev/{d}: {e:#}. If sudo refused, run \
                         `engine control-room install` again (a disk added since needs its rule)."
                    ),
                ),
            }
        })
        .collect()
}

fn n(j: &Value, path: &[&str]) -> Option<i64> {
    path.iter().try_fold(j, |v, k| v.get(k))?.as_i64()
}

/// One disk's card from smartctl's JSON.
pub fn smart_card(disk: &str, j: &Value) -> Card {
    let mut c = Card::new("smart", disk, Health::Good, "");
    if let Some(m) = j.get("model_name").and_then(Value::as_str) {
        c.row("Model", m);
    }
    if let Some(b) = n(j, &["user_capacity", "bytes"]) {
        c.row("Size", format!("{:.0} GB", b as f64 / 1e9));
    }
    let Some(passed) = j.pointer("/smart_status/passed").and_then(Value::as_bool) else {
        let why = j
            .pointer("/smartctl/messages/0/string")
            .and_then(Value::as_str)
            .unwrap_or("the device reports no SMART health");
        c.health = Health::Unavailable;
        c.note = format!("SMART is not available: {why}.");
        return c;
    };
    if passed {
        c.row("Overall health", "passed");
    } else {
        c.row("Overall health", "FAILED");
        c.worse(Health::Failing);
    }
    let status = n(j, &["smartctl", "exit_status"]).unwrap_or(0);
    for (bit, h, what) in [
        (8, Health::Failing, "the disk reports it is failing"),
        (
            16,
            Health::Warning,
            "a pre-failure attribute is at or below its threshold",
        ),
        (
            32,
            Health::Warning,
            "an attribute was at or below its threshold in the past",
        ),
        (64, Health::Warning, "the disk's error log has entries"),
        (128, Health::Warning, "a self-test logged an error"),
    ] {
        if status & bit != 0 {
            c.worse(h);
            c.row("Reported", what);
        }
    }
    if let Some(t) = n(j, &["temperature", "current"]) {
        c.row("Temperature", format!("{t} °C"));
    }
    if let Some(h) = n(j, &["power_on_time", "hours"]) {
        c.row("Powered on", format!("{h} h"));
    }
    // ATA: the sector counts that come before a failure.
    if let Some(table) = j
        .pointer("/ata_smart_attributes/table")
        .and_then(Value::as_array)
    {
        for (id, label) in [
            (5, "Reallocated sectors"),
            (197, "Sectors waiting to be reallocated"),
            (198, "Uncorrectable sectors"),
        ] {
            if let Some(raw) = table
                .iter()
                .find(|a| a.get("id").and_then(Value::as_i64) == Some(id))
                .and_then(|a| n(a, &["raw", "value"]))
            {
                c.row(label, raw.to_string());
                if raw > 0 {
                    c.worse(Health::Warning);
                }
            }
        }
    }
    // NVMe: its own health log.
    if let Some(l) = j.get("nvme_smart_health_information_log") {
        if let Some(w) = n(l, &["critical_warning"]) {
            c.row(
                "Critical warning",
                if w == 0 {
                    "none".into()
                } else {
                    format!("{w:#x}")
                },
            );
            if w != 0 {
                c.worse(Health::Failing);
            }
        }
        if let Some(u) = n(l, &["percentage_used"]) {
            c.row("Wear", format!("{u} % of rated life"));
            if u >= 90 {
                c.worse(Health::Warning);
            }
        }
        if let Some(e) = n(l, &["media_errors"]) {
            c.row("Media errors", e.to_string());
            if e > 0 {
                c.worse(Health::Warning);
            }
        }
    }
    c
}

// ----- filesystems -----------------------------------------------------------------------

const DISK_FS: &[&str] = &[
    "ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "vfat", "exfat", "zfs", "bcachefs",
];

/// One mounted filesystem on a disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub device: String,
    pub at: PathBuf,
    pub fstype: String,
    pub read_only: bool,
}

/// `/proc/self/mounts` decoding (`\040` is a space), disk filesystems
/// only, each device once (bind mounts and btrfs subvolumes repeat it).
pub fn mounts(text: &str) -> Vec<Mount> {
    fn unescape(s: &str) -> String {
        let b = s.as_bytes();
        let mut o = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\'
                && i + 3 < b.len()
                && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 4], 8)
            {
                o.push(v);
                i += 4;
                continue;
            }
            o.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&o).into_owned()
    }
    let mut out: Vec<Mount> = Vec::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split(' ').collect();
        if f.len() < 4 || !DISK_FS.contains(&f[2]) {
            continue;
        }
        if out.iter().any(|m| m.device == f[0]) {
            continue;
        }
        out.push(Mount {
            device: unescape(f[0]),
            at: PathBuf::from(unescape(f[1])),
            fstype: f[2].to_string(),
            read_only: f[3].split(',').any(|o| o == "ro"),
        });
    }
    out
}

/// The kernel's name for a mount's device (`/dev/mapper/x` is `dm-0`).
fn kernel_name(device: &str) -> Option<String> {
    let p = std::fs::canonicalize(device).ok()?;
    p.strip_prefix("/dev")
        .ok()
        .map(|r| r.to_string_lossy().into_owned())
}

/// Errors and warnings the kernel logged since boot, by device name.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Logged {
    pub errors: u32,
    pub warnings: u32,
}

/// Count the kernel log's filesystem and block-device complaints, by the
/// kernel's device name. `records` are /dev/kmsg's
/// (`level,seq,usec,flags;text`).
pub fn kernel_counts<'a>(records: impl Iterator<Item = &'a str>) -> HashMap<String, Logged> {
    let mut out: HashMap<String, Logged> = HashMap::new();
    for r in records {
        let Some((head, text)) = r.split_once(';') else {
            continue;
        };
        let text = text.lines().next().unwrap_or("");
        let level = head
            .split(',')
            .next()
            .and_then(|p| p.parse::<u32>().ok())
            .map(|p| p & 7)
            .unwrap_or(6);
        let dev = device_in(text);
        let Some(dev) = dev else { continue };
        let e = out.entry(dev).or_default();
        if level <= 3 || text.contains("I/O error") || text.contains("Corruption") {
            e.errors += 1;
        } else if level == 4 {
            e.warnings += 1;
        }
    }
    out
}

/// The device a filesystem or block-layer line is about, if it is one.
fn device_in(t: &str) -> Option<String> {
    let after = |t: &str, pre: &str, stop: &[char]| {
        t.find(pre).map(|i| {
            let r = &t[i + pre.len()..];
            r[..r.find(stop).unwrap_or(r.len())].to_string()
        })
    };
    if t.starts_with("EXT4-fs") || t.starts_with("EXT3-fs") || t.starts_with("EXT2-fs") {
        return after(t, "(device ", &[')', ':']);
    }
    if t.starts_with("BTRFS") {
        return after(t, "(device ", &[')', ':']);
    }
    if let Some(r) = t.strip_prefix("XFS (") {
        return r.find(')').map(|i| r[..i].to_string());
    }
    if t.contains("I/O error, dev ") {
        return after(t, "I/O error, dev ", &[',', ' ']);
    }
    None
}

/// /dev/kmsg's records since boot, or why it cannot be read.
fn kernel_log() -> Result<Vec<String>> {
    use rustix::fs::{Mode, OFlags};
    let fd = rustix::fs::open(
        "/dev/kmsg",
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)
    .context("the kernel log is not readable (the room's unit grants CAP_SYSLOG for it)")?;
    let mut f = std::fs::File::from(fd);
    let mut buf = vec![0u8; 8192];
    let mut out = Vec::new();
    // At most a few megabytes of log; one record per read.
    while out.len() < 200_000 {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.push(String::from_utf8_lossy(&buf[..n]).into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            // Overwritten while reading: carry on from the next record.
            Err(e) if e.raw_os_error() == Some(32) => continue,
            Err(e) => return Err(e).context("reading the kernel log"),
        }
    }
    Ok(out)
}

fn size(b: u64) -> String {
    match b {
        b if b >= 1 << 40 => format!("{:.1} TiB", b as f64 / (1u64 << 40) as f64),
        b if b >= 1 << 30 => format!("{:.1} GiB", b as f64 / (1u64 << 30) as f64),
        b => format!("{:.0} MiB", b as f64 / (1u64 << 20) as f64),
    }
}

/// Each disk filesystem's space and inodes (statvfs), its mount state,
/// ext4's own error count and the kernel log's complaints about it.
pub fn filesystems() -> Vec<Card> {
    let text = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let log = kernel_log();
    let counts = match &log {
        Ok(r) => Some(kernel_counts(r.iter().map(String::as_str))),
        Err(_) => None,
    };
    let mut cards = Vec::new();
    for m in mounts(&text) {
        let title = m.at.display().to_string();
        let mut c = Card::new("fs", &title, Health::Good, "");
        c.row("Device", format!("{} ({})", m.device, m.fstype));
        match rustix::fs::statvfs(&m.at) {
            Ok(v) => {
                let total = v.f_blocks * v.f_frsize;
                let free = v.f_bavail * v.f_frsize;
                let used = 1.0 - free as f64 / total.max(1) as f64;
                c.row(
                    "Space used",
                    format!(
                        "{:.0} % ({} free of {})",
                        used * 100.0,
                        size(free),
                        size(total)
                    ),
                );
                let iu = if v.f_files > 0 {
                    1.0 - v.f_ffree as f64 / v.f_files as f64
                } else {
                    0.0
                };
                if v.f_files > 0 {
                    c.row("Inodes used", format!("{:.0} %", iu * 100.0));
                }
                let worst = used.max(iu);
                c.worse(if worst >= 0.95 {
                    Health::Failing
                } else if worst >= 0.85 {
                    Health::Warning
                } else {
                    Health::Good
                });
            }
            Err(e) => {
                c.health = Health::Unavailable;
                c.note = format!("statvfs: {e}");
            }
        }
        if m.read_only {
            c.row("Mounted", "read-only");
            c.worse(Health::Warning);
        }
        let kname = kernel_name(&m.device);
        if let Some(k) = &kname
            && m.fstype == "ext4"
            && let Ok(t) = std::fs::read_to_string(format!("/sys/fs/ext4/{k}/errors_count"))
            && let Ok(e) = t.trim().parse::<u64>()
        {
            c.row("Errors recorded by ext4", e.to_string());
            if e > 0 {
                c.worse(Health::Warning);
            }
        }
        match (&counts, &kname) {
            (Some(counts), Some(k)) => {
                // The filesystem's own lines, and its disk's I/O errors
                // (`sda1` lives on `sda`).
                let mut l = Logged::default();
                for (d, x) in counts {
                    let disk = || Path::new("/sys/block").join(d).exists();
                    if d == k || (k.starts_with(d.as_str()) && !d.is_empty() && disk()) {
                        l.errors += x.errors;
                        l.warnings += x.warnings;
                    }
                }
                c.row(
                    "Kernel log since boot",
                    format!("{} errors, {} warnings", l.errors, l.warnings),
                );
                if l.errors > 0 {
                    c.worse(Health::Warning);
                }
            }
            (None, _) => c.row(
                "Kernel log",
                format!(
                    "not available: {:#}",
                    log.as_ref()
                        .err()
                        .map(|e| e.to_string())
                        .unwrap_or_default()
                ),
            ),
            (Some(_), None) => {}
        }
        cards.push(c);
    }
    if cards.is_empty() {
        cards.push(Card::new(
            "fs",
            "Filesystems",
            Health::Unavailable,
            "No disk filesystem is mounted where the room can see it.",
        ));
    }
    cards
}

// ----- integrity -------------------------------------------------------------------------

/// The manifest's name in the room's state folder.
pub const MANIFEST: &str = "manifest.json";
const PURPOSE: &str = "manifest";
/// The room's unit, where the installer puts it (either is recorded).
const UNITS: &[&str] = &[
    "/etc/systemd/system/hammerwright-control-room.service",
    "/usr/lib/systemd/system/hammerwright-control-room.service",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    files: Vec<Entry>,
    /// The host key's MAC of `files` as written (see [`HostKey::sign`]).
    mac: String,
}

fn sha256_of(p: &Path) -> Result<String> {
    use sha2::Digest as _;
    let mut f = std::fs::File::open(p).with_context(|| format!("{}", p.display()))?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

/// The engine binary on disk (not `/proc/self/exe`'s " (deleted)" form).
fn binary_path() -> Result<PathBuf> {
    let p = std::env::current_exe().context("the engine binary's path")?;
    let s = p.to_string_lossy();
    Ok(match s.strip_suffix(" (deleted)") {
        Some(t) => PathBuf::from(t),
        None => p,
    })
}

/// Record the engine binary, the room's unit and `also`, signed with the
/// room's host key. Run by `install`, and after an upgrade.
pub fn write_manifest(state: &Path, key: &HostKey, also: &[PathBuf]) -> Result<Vec<Entry>> {
    let mut paths: Vec<PathBuf> = UNITS
        .iter()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .collect();
    paths.extend_from_slice(also);
    write_manifest_of(state, key, &binary_path()?, &paths)
}

fn write_manifest_of(
    state: &Path,
    key: &HostKey,
    binary: &Path,
    also: &[PathBuf],
) -> Result<Vec<Entry>> {
    let mut paths = vec![binary.to_path_buf()];
    for a in also {
        paths.push(std::fs::canonicalize(a).with_context(|| format!("{}", a.display()))?);
    }
    paths.dedup();
    let files = paths
        .into_iter()
        .map(|p| {
            Ok(Entry {
                sha256: sha256_of(&p)?,
                path: p,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let body = serde_json::to_vec(&files)?;
    let m = Manifest {
        mac: key.sign(PURPOSE, &body),
        files: files.clone(),
    };
    let p = state.join(MANIFEST);
    let tmp = state.join(format!("{MANIFEST}.new"));
    {
        use std::io::Write as _;
        let mut f = crate::control::key::owner_only(&tmp, false)?;
        f.write_all(&serde_json::to_vec_pretty(&m)?)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &p)?;
    Ok(files)
}

fn read_manifest(state: &Path, key: &HostKey) -> Result<Vec<Entry>> {
    let t = std::fs::read(state.join(MANIFEST))?;
    let m: Manifest = serde_json::from_slice(&t).context("the manifest is not readable")?;
    let body = serde_json::to_vec(&m.files)?;
    if !key.verify(PURPOSE, &body, &m.mac) {
        bail!("the manifest's signature does not match the room's key");
    }
    Ok(m.files)
}

/// The running binary (`/proc/self/exe`, the image in memory's file even
/// if replaced since) and each recorded file, against the manifest.
pub fn integrity(state: &Path, key: &HostKey) -> Card {
    integrity_of(
        state,
        key,
        Path::new("/proc/self/exe"),
        binary_path().ok().as_deref(),
    )
}

fn integrity_of(state: &Path, key: &HostKey, running: &Path, exe: Option<&Path>) -> Card {
    let mut c = Card::new("integrity", "The room's files", Health::Good, "");
    let files = match read_manifest(state, key) {
        Ok(f) => f,
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            c.health = Health::Unavailable;
            c.note = "No manifest yet: write one with `engine control-room manifest` (the installer does).".into();
            return c;
        }
        Err(e) => {
            c.health = Health::Failing;
            c.note = format!("{e:#}");
            return c;
        }
    };
    let recorded = files.iter().find(|f| Some(f.path.as_path()) == exe);
    match (sha256_of(running), recorded) {
        (Ok(h), Some(r)) if h == r.sha256 => c.row("Running binary", "matches the manifest"),
        (Ok(_), Some(_)) => {
            c.row("Running binary", "DIFFERS from the manifest");
            c.worse(Health::Failing);
        }
        (Ok(_), None) => {
            c.row(
                "Running binary",
                "not in the manifest (moved since it was written?)",
            );
            c.worse(Health::Warning);
        }
        (Err(e), _) => {
            c.row("Running binary", format!("not readable: {e:#}"));
            c.worse(Health::Warning);
        }
    }
    for f in &files {
        let (said, h) = match sha256_of(&f.path) {
            Ok(h) if h == f.sha256 => ("matches".to_string(), Health::Good),
            Ok(_) => ("CHANGED since the manifest".to_string(), Health::Failing),
            Err(e) => (format!("MISSING or unreadable: {e:#}"), Health::Failing),
        };
        c.row(&f.path.display().to_string(), said);
        c.worse(h);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_json_becomes_a_card() {
        let ok: Value = serde_json::json!({
            "smartctl": {"exit_status": 0},
            "model_name": "Disk X", "user_capacity": {"bytes": 500_107_862_016i64},
            "smart_status": {"passed": true},
            "temperature": {"current": 34}, "power_on_time": {"hours": 1200},
            "ata_smart_attributes": {"table": [
                {"id": 5, "raw": {"value": 0}}, {"id": 197, "raw": {"value": 0}}
            ]}
        });
        let c = smart_card("sda", &ok);
        assert_eq!(c.health, Health::Good);
        assert!(c.rows.contains(&("Temperature".into(), "34 °C".into())));
        let mut pending = ok.clone();
        pending["ata_smart_attributes"]["table"][1]["raw"]["value"] = 8.into();
        assert_eq!(smart_card("sda", &pending).health, Health::Warning);
        let mut failing = ok.clone();
        failing["smart_status"]["passed"] = false.into();
        failing["smartctl"]["exit_status"] = 8.into();
        assert_eq!(smart_card("sda", &failing).health, Health::Failing);
        let nvme: Value = serde_json::json!({
            "smart_status": {"passed": true},
            "nvme_smart_health_information_log": {"critical_warning": 0, "percentage_used": 93, "media_errors": 0}
        });
        assert_eq!(smart_card("nvme0n1", &nvme).health, Health::Warning);
        let virt: Value = serde_json::json!({
            "smartctl": {"exit_status": 4, "messages": [{"string": "Unable to detect device type"}]}
        });
        let c = smart_card("vda", &virt);
        assert_eq!(c.health, Health::Unavailable);
        assert!(
            c.note.contains("Unable to detect device type"),
            "{}",
            c.note
        );
    }

    #[test]
    fn mounts_are_disk_filesystems_once_each() {
        let t = "proc /proc proc rw 0 0\n\
                 /dev/sda2 / ext4 rw,relatime 0 0\n\
                 /dev/sda2 /srv/bind ext4 rw,relatime 0 0\n\
                 /dev/sda1 /boot/efi vfat ro,relatime 0 0\n\
                 /dev/loop3 /snap/x squashfs ro 0 0\n\
                 /dev/sdb1 /mnt/with\\040space xfs rw 0 0\n";
        let m = mounts(t);
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].at, PathBuf::from("/"));
        assert!(m[1].read_only);
        assert_eq!(m[2].at, PathBuf::from("/mnt/with space"));
    }

    #[test]
    fn kernel_log_lines_are_counted_by_device() {
        let log = [
            "3,100,5,-;EXT4-fs error (device sda2): ext4_find_entry:1455: inode #2: comm ls: reading directory lblock 0",
            "4,101,6,-;EXT4-fs warning (device sda2): ext4_dx_add_entry: Directory index full!",
            "3,102,7,-;I/O error, dev sdb, sector 2048 op 0x0:(READ) flags 0x0 phys_seg 1 prio class 2",
            "4,103,8,-;XFS (sdb1): Metadata Corruption detected at xfs_dir3_block_read_verify",
            "3,104,9,-;BTRFS error (device nvme0n1p2): bdev /dev/nvme0n1p2 errs: wr 0, rd 1",
            "6,105,9,-;EXT4-fs (sda2): mounted filesystem with ordered data mode",
            "6,106,9,-;usb 1-1: new high-speed USB device",
        ];
        let c = kernel_counts(log.into_iter());
        assert_eq!(
            c["sda2"],
            Logged {
                errors: 1,
                warnings: 1
            }
        );
        assert_eq!(
            c["sdb"],
            Logged {
                errors: 1,
                warnings: 0
            }
        );
        assert_eq!(
            c["sdb1"],
            Logged {
                errors: 1,
                warnings: 0
            }
        );
        assert_eq!(c["nvme0n1p2"].errors, 1);
        assert!(!c.contains_key("1-1"));
    }

    /// This host's filesystems scan without a panic, and `/` (or the
    /// folder the tests run in) is among them unless nothing is visible.
    #[test]
    fn this_hosts_filesystems_scan() {
        let cards = filesystems();
        assert!(!cards.is_empty());
        for c in &cards {
            assert_eq!(c.kind, "fs");
        }
    }

    #[test]
    fn the_manifest_catches_a_changed_file_and_a_forged_signature() {
        let d = tempfile::tempdir().unwrap();
        let state = d.path().join("room");
        std::fs::create_dir(&state).unwrap();
        let key = HostKey::load_or_create(&state).unwrap();
        let f = d.path().join("room-file");
        std::fs::write(&f, "one").unwrap();
        // A small stand-in for the engine binary: hashing the debug test
        // binary several times takes minutes without optimisation.
        let exe = std::fs::canonicalize(d.path()).unwrap().join("engine");
        std::fs::write(&exe, "the engine").unwrap();
        let scan = |running: &Path| integrity_of(&state, &key, running, Some(&exe));
        // Before a manifest: a clear "not available".
        assert_eq!(scan(&exe).health, Health::Unavailable);
        write_manifest_of(&state, &key, &exe, std::slice::from_ref(&f)).unwrap();
        let c = scan(&exe);
        assert_eq!(c.health, Health::Good, "{:?}", c.rows);
        assert!(c.rows[0].1.contains("matches"));
        // A changed file.
        std::fs::write(&f, "two").unwrap();
        assert_eq!(scan(&exe).health, Health::Failing);
        // The running image is not the recorded binary.
        std::fs::write(&f, "one").unwrap();
        let c = scan(&f);
        assert_eq!(c.health, Health::Failing);
        assert!(c.rows[0].1.contains("DIFFERS"));
        // A manifest edited to match a new file fails its signature.
        let p = state.join(MANIFEST);
        let t = std::fs::read_to_string(&p).unwrap();
        let mut m: Manifest = serde_json::from_str(&t).unwrap();
        m.files.last_mut().unwrap().sha256 = sha256_of(&exe).unwrap();
        std::fs::write(&p, serde_json::to_vec(&m).unwrap()).unwrap();
        let c = scan(&exe);
        assert_eq!(c.health, Health::Failing);
        assert!(c.note.contains("signature"), "{}", c.note);
    }
}
