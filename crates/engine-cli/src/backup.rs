//! `engine backup`: scheduled backups with point-in-time recovery (spec
//! v1.1, "Backup and restore"; guide `docs/content/docs/backups.md`).
//!
//! * `run`: a PostgreSQL base backup (`pg_basebackup`, plain format, WAL
//!   streamed alongside), the media store and the published output, into
//!   a target: a local folder or an S3 bucket (engine-s3). Files are stored
//!   once by their SHA-256 (`objects/aa/<sha256>`), so a file unchanged
//!   since the last backup (a table segment, a photo, a page) is not
//!   stored or uploaded again. The manifest (`backups/<id>.json`, every
//!   file with its size and SHA-256) is written last: a backup without
//!   one never happened.
//! * `wal-push` / `wal-fetch`: PostgreSQL's `archive_command` and
//!   `restore_command` (`wal/<segment>`).
//! * `prune`: `[backup] keep_daily` / `keep_weekly`, then the objects and
//!   WAL no kept backup needs.
//! * `restore`: a data directory with `recovery_target_time`, the media and
//!   the published output, every file checked against the manifest.
//!
//! * With `encrypt = true` all of it is sealed on its way to the target
//!   ([`seal`]).
//!
//! Only the three sources are read: never the site folder, the capsule
//! store or a key file, so a backup never holds the cell's signing key
//! (D017) or the site key.

// Builds without `s3` have a folder target only; without `jobs`, no schedule.
#![cfg_attr(
    not(all(feature = "s3", feature = "jobs")),
    allow(dead_code, unused_variables, unused_mut, irrefutable_let_patterns)
)]

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Datelike, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use clap::Subcommand;
use engine_core::builder;
use engine_core::config::SiteConfig;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::SiteArg;

pub mod seal;

use seal::{Keys, SEALED};

/// The scheduled backup's job kind: leader-only, like the Site
/// maintenance page's kinds (D039).
pub const KIND: &str = "maintenance.backup";

const MANIFESTS: &str = "backups/";
const OBJECTS: &str = "objects/";
const WAL: &str = "wal/";
/// The list of erased people (`engine_auth::privacy`), one file each:
/// never pruned, and not part of a backup, so a restore doesn't undo it.
const ERASURES: &str = "erasures/";
/// How long an unfinished file stays in a folder target's `.tmp`: far longer
/// than storing any one file takes.
const TMP_KEPT: Duration = Duration::from_secs(24 * 3600);

#[derive(Subcommand)]
pub enum BackupCmd {
    /// Take a backup now: the database (base backup), media and published
    /// output, then prune by `[backup] keep_daily` / `keep_weekly`.
    Run {
        #[command(flatten)]
        site: SiteArg,
        /// Don't prune afterwards.
        #[arg(long)]
        no_prune: bool,
    },
    /// PostgreSQL's `archive_command`: `engine backup wal-push --site <dir> %p`.
    WalPush {
        #[command(flatten)]
        site: SiteArg,
        /// The WAL file (`%p`).
        path: PathBuf,
    },
    /// PostgreSQL's `restore_command`: `engine backup wal-fetch --site <dir> %f %p`.
    WalFetch {
        #[command(flatten)]
        site: SiteArg,
        /// The file's name (`%f`).
        name: String,
        /// Where to put it (`%p`).
        dest: PathBuf,
        /// With `encrypt = true`, take WAL stored before that too. A restore
        /// of an unencrypted backup sets it.
        #[arg(long)]
        allow_plain: bool,
    },
    /// Make a key for `[backup] encrypt = true`. Keep a copy away from the
    /// backups.
    NewKey {
        /// Write it to this new file (mode 0600), not to standard output.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// The backups kept in the target.
    List {
        #[command(flatten)]
        site: SiteArg,
    },
    /// Remove backups past `keep_daily` / `keep_weekly`, and the files and
    /// WAL no kept backup needs.
    Prune {
        #[command(flatten)]
        site: SiteArg,
        /// Only say what would go.
        #[arg(long)]
        dry_run: bool,
    },
    /// Rebuild a data directory, the media and the published output as
    /// they were at a time (point-in-time recovery).
    Restore {
        #[command(flatten)]
        site: SiteArg,
        /// `latest`, or a time like `2026-12-14T10:15:00Z`
        /// (`2026-12-14 10:15:00` is UTC).
        #[arg(long)]
        to: String,
        /// An empty or new folder: gets `db/`, `media/` and `public/`.
        #[arg(long)]
        into: PathBuf,
        /// The engine binary PostgreSQL's `restore_command` runs (default:
        /// this one).
        #[arg(long)]
        engine: Option<PathBuf>,
        /// With `encrypt = true`, restore from the unencrypted backups made
        /// before that too. Nothing proves who wrote those.
        #[arg(long)]
        allow_plain: bool,
    },
}

/// `wal-fetch` failed, as opposed to "there is no such file" (1).
/// PostgreSQL reads 1 to 125 as the end of the archive and would open the
/// database there; above 125 it stops the recovery.
const WAL_FETCH_FAILED: i32 = 200;

pub fn cmd(c: BackupCmd) -> Result<()> {
    let rt = crate::runtime()?;
    match c {
        BackupCmd::Run { site, no_prune } => {
            let b = Backup::open(&site.site)?;
            let r = rt.block_on(b.run())?;
            println!("{r}");
            if !no_prune {
                let p = rt.block_on(or_stopped(b.prune(false)))?;
                println!("{p}");
            }
        }
        BackupCmd::WalPush { site, path } => {
            let b = Backup::open(&site.site)?;
            rt.block_on(b.wal_push(&path))?;
        }
        BackupCmd::WalFetch {
            site,
            name,
            dest,
            allow_plain,
        } => {
            let got = Backup::open(&site.site)
                .and_then(|b| rt.block_on(b.wal_fetch(&name, &dest, allow_plain)));
            match got {
                Ok(true) => {}
                // PostgreSQL asks for files that may not exist (the next
                // timeline's history): a quiet non-zero exit.
                Ok(false) => std::process::exit(1),
                Err(e) => {
                    eprintln!("engine backup wal-fetch {name}: {e:#}");
                    std::process::exit(WAL_FETCH_FAILED);
                }
            }
        }
        BackupCmd::NewKey { out } => seal::new_key_cmd(out.as_deref())?,
        BackupCmd::List { site } => {
            let b = Backup::open(&site.site)?;
            let (all, unread) = rt.block_on(b.survey())?;
            for m in &all {
                let size: u64 = m.files.iter().map(|f| f.size).sum();
                println!(
                    "{}  consistent from {}  {} file(s), {} MiB{}",
                    m.id,
                    m.finished,
                    m.files.len(),
                    size >> 20,
                    if m.key.is_some() { ", encrypted" } else { "" }
                );
            }
            for u in &unread {
                println!("{}  can't be read: {}", u.id, u.why);
            }
            if !unread.is_empty() {
                bail!("{} backup(s) can't be read", unread.len());
            }
        }
        BackupCmd::Prune { site, dry_run } => {
            let b = Backup::open(&site.site)?;
            println!("{}", rt.block_on(b.prune(dry_run))?);
        }
        BackupCmd::Restore {
            site,
            to,
            into,
            engine,
            allow_plain,
        } => {
            let b = Backup::open(&site.site)?;
            let to = Target::parse(&to)?;
            let engine = match engine {
                Some(e) => e,
                None => std::env::current_exe()?,
            };
            let r = rt.block_on(b.restore(to, &into, &engine, allow_plain))?;
            println!("{r}");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- config

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    target: String,
    every: Option<String>,
    #[serde(default = "seven")]
    keep_daily: u32,
    #[serde(default = "four")]
    keep_weekly: u32,
    #[serde(default)]
    fast_checkpoint: bool,
    max_rate: Option<String>,
    staging: Option<PathBuf>,
    #[serde(default)]
    encrypt: bool,
    key_file: Option<PathBuf>,
    previous_key_file: Option<PathBuf>,
    // A bucket (`target = "s3"`), as in `[publish]`.
    bucket: Option<String>,
    prefix: Option<String>,
    endpoint: Option<String>,
    region: Option<String>,
    path_style: Option<bool>,
    credentials: Option<toml::Value>,
}

fn seven() -> u32 {
    7
}
fn four() -> u32 {
    4
}

/// `[backup]` in site.toml.
#[derive(Debug, Clone)]
pub struct Config {
    pub to: Store,
    /// The schedule (`every = "1d"`); none: only `engine backup run`.
    pub every: Option<Duration>,
    pub keep_daily: u32,
    pub keep_weekly: u32,
    pub fast_checkpoint: bool,
    pub max_rate: Option<String>,
    /// Where the base backup is put together first, for a bucket target or
    /// an encrypted one.
    pub staging: PathBuf,
    pub seal: seal::Settings,
}

impl Config {
    pub fn from_site(site: &Path, cfg: &SiteConfig) -> Result<Option<Config>> {
        let Some(t) = &cfg.backup else {
            return Ok(None);
        };
        let raw: Raw = t
            .clone()
            .try_into()
            .map_err(|e| anyhow::anyhow!("[backup]: {e}"))?;
        let every = raw
            .every
            .as_deref()
            .map(span)
            .transpose()
            .context("[backup] every")?;
        if let Some(r) = &raw.max_rate
            && !r
                .trim_end_matches(['k', 'M'])
                .bytes()
                .all(|b| b.is_ascii_digit())
        {
            bail!("[backup] max_rate is like \"32M\" or \"500k\" (pg_basebackup --max-rate)");
        }
        let abs = |p: &Path| {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                site.join(p)
            }
        };
        let to = if raw.target == "s3" {
            s3_store(&raw, site)?
        } else {
            if raw.bucket.is_some() || raw.endpoint.is_some() {
                bail!("[backup] bucket and endpoint go with target = \"s3\"");
            }
            Store::Folder(abs(Path::new(&raw.target)))
        };
        Ok(Some(Config {
            to,
            every,
            keep_daily: raw.keep_daily,
            keep_weekly: raw.keep_weekly,
            fast_checkpoint: raw.fast_checkpoint,
            max_rate: raw.max_rate,
            staging: abs(raw
                .staging
                .as_deref()
                .unwrap_or(Path::new(".backup-staging"))),
            seal: seal::Settings {
                encrypt: raw.encrypt,
                key_file: raw.key_file.as_deref().map(abs),
                previous_key_file: raw.previous_key_file.as_deref().map(abs),
            },
        }))
    }
}

#[cfg(feature = "s3")]
fn s3_store(raw: &Raw, site: &Path) -> Result<Store> {
    let mut t = toml::Table::new();
    t.insert("target".into(), "s3".into());
    let mut put = |k: &str, v: Option<toml::Value>| {
        if let Some(v) = v {
            t.insert(k.into(), v);
        }
    };
    put("bucket", raw.bucket.clone().map(Into::into));
    put("prefix", raw.prefix.clone().map(Into::into));
    put("endpoint", raw.endpoint.clone().map(Into::into));
    put("region", raw.region.clone().map(Into::into));
    put("path_style", raw.path_style.map(Into::into));
    put("credentials", raw.credentials.clone());
    let cfg = engine_s3::S3Config::from_site(Some(&t), site).map_err(|e| {
        anyhow::anyhow!(
            "[backup]: {}",
            e.to_string().replace("[publish]", "[backup]")
        )
    })?;
    Ok(Store::Bucket(engine_s3::S3::new(cfg)?))
}

#[cfg(not(feature = "s3"))]
fn s3_store(_: &Raw, _: &Path) -> Result<Store> {
    bail!("[backup] target = \"s3\" needs an engine built with the `s3` feature")
}

/// The scheduled backup, if `[backup] every` is set.
#[cfg(feature = "jobs")]
pub fn schedules(site: &Path, cfg: &SiteConfig) -> Result<Vec<engine_jobs::Schedule>> {
    Ok(Config::from_site(site, cfg)?
        .and_then(|c| c.every)
        .map(|every| engine_jobs::Schedule {
            name: KIND.into(),
            kind: KIND.into(),
            every,
            payload: serde_json::json!({}),
        })
        .into_iter()
        .collect())
}

/// The scheduled backup's handler: refused (not failed, so not retried)
/// past the disk watermark, as the Site maintenance jobs are (D039).
#[cfg(feature = "jobs")]
pub fn register(h: &mut engine_jobs::Handlers, site: &Path, cfg: &SiteConfig) -> Result<()> {
    if Config::from_site(site, cfg)?.is_none() {
        return Ok(());
    }
    let site = site.to_path_buf();
    h.register(KIND, move |_ctx| {
        let site = site.clone();
        async move {
            let rt = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                let b = Backup::open(&site)?;
                if let Some(why) = b.refusal() {
                    engine_core::log::warn(&format!("backup: refused: {why}"));
                    return Ok(());
                }
                let r = rt.block_on(b.run())?;
                println!("{r}");
                println!("{}", rt.block_on(b.prune(false))?);
                Ok(())
            })
            .await
            .context("the backup job stopped")?
        }
    });
    Ok(())
}

/// Where job workers start: say now that the scheduled backups can't run for
/// want of a key, not only when the first one fails.
#[cfg(feature = "jobs")]
pub fn warn_without_key(site: &Path, cfg: &SiteConfig) {
    if let Some(why) = no_key(site, cfg) {
        engine_core::log::warn(&format!("backup: the scheduled backups can't run: {why}"));
    }
}

/// Why the scheduled backups, if there are any, have no usable key.
#[cfg(feature = "jobs")]
fn no_key(site: &Path, cfg: &SiteConfig) -> Option<String> {
    let c = Config::from_site(site, cfg).ok().flatten()?;
    c.every?;
    Keys::load(&c.seal).err().map(|e| format!("{e:#}"))
}

/// `engine doctor`: whether the backups are encrypted.
pub fn doctor_report(site: &Path, cfg: &SiteConfig) -> String {
    match Config::from_site(site, cfg) {
        Ok(None) => String::new(),
        Ok(Some(c)) => seal::doctor_report(&c.seal, !matches!(c.to, Store::Folder(_))),
        Err(e) => format!("\nBackups\n  warning: {e:#}\n"),
    }
}

// ---------------------------------------------------------------- store

/// Where backups go.
#[derive(Clone)]
pub enum Store {
    Folder(PathBuf),
    #[cfg(feature = "s3")]
    Bucket(engine_s3::S3),
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

impl Store {
    fn describe(&self) -> String {
        match self {
            Store::Folder(p) => p.display().to_string(),
            #[cfg(feature = "s3")]
            Store::Bucket(s) => s.describe(),
        }
    }

    #[cfg(feature = "s3")]
    fn key(s: &engine_s3::S3, rel: &str) -> String {
        format!("{}{rel}", s.cfg.prefix)
    }

    /// Store `path` as `rel`. A folder target may take the file by rename
    /// (`take`); otherwise it is copied to a temporary name, synced and
    /// renamed, so a reader never sees half a file.
    async fn put_file(&self, rel: &str, path: &Path, sha: &str, take: bool) -> Result<()> {
        match self {
            Store::Folder(root) => {
                let dest = root.join(rel);
                private_dir(dest.parent().expect("a parent"))?;
                if take && fs::rename(path, &dest).is_ok() {
                    return set_mode(&dest, 0o600);
                }
                let tmp = tmp_in(root)?;
                fs::copy(path, &tmp).with_context(|| format!("copying {}", path.display()))?;
                set_mode(&tmp, 0o600)?;
                fs::File::open(&tmp)?.sync_all()?;
                fs::rename(&tmp, &dest)?;
                Ok(())
            }
            #[cfg(feature = "s3")]
            Store::Bucket(s) => s.bucket.put_file(&Self::key(s, rel), path, sha).await,
        }
    }

    async fn put_bytes(&self, rel: &str, body: &[u8]) -> Result<()> {
        match self {
            Store::Folder(root) => {
                let dest = root.join(rel);
                private_dir(dest.parent().expect("a parent"))?;
                let tmp = tmp_in(root)?;
                let mut f = {
                    use std::os::unix::fs::OpenOptionsExt;
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&tmp)?
                };
                f.write_all(body)?;
                f.sync_all()?;
                fs::rename(&tmp, &dest)?;
                if let Some(d) = dest.parent() {
                    fs::File::open(d)?.sync_all()?;
                }
                Ok(())
            }
            #[cfg(feature = "s3")]
            Store::Bucket(s) => {
                let opts = engine_s3::PutOptions {
                    content_type: "application/json".into(),
                    cache_control: "no-store".into(),
                    sha256: Some(hex(&Sha256::digest(body))),
                    ..Default::default()
                };
                s.bucket.put(&Self::key(s, rel), body, &opts).await?;
                Ok(())
            }
        }
    }

    /// Fetch `rel` into `dest`: its size and SHA-256, or `None`. Not synced:
    /// a restore syncs all its files at the end, PostgreSQL the WAL it keeps.
    async fn get_file(&self, rel: &str, dest: &Path) -> Result<Option<(u64, String)>> {
        match self {
            Store::Folder(root) => {
                let src = root.join(rel);
                let mut f = match fs::File::open(&src) {
                    Ok(f) => f,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e).with_context(|| format!("{}", src.display())),
                };
                let mut out =
                    fs::File::create(dest).with_context(|| format!("{}", dest.display()))?;
                let mut h = Sha256::new();
                let mut buf = vec![0u8; 1 << 20];
                let mut n = 0u64;
                loop {
                    let k = f.read(&mut buf)?;
                    if k == 0 {
                        break;
                    }
                    h.update(&buf[..k]);
                    out.write_all(&buf[..k])?;
                    n += k as u64;
                }
                Ok(Some((n, hex(&h.finalize()))))
            }
            #[cfg(feature = "s3")]
            Store::Bucket(s) => s.bucket.get_file(&Self::key(s, rel), dest).await,
        }
    }

    async fn get_bytes(&self, rel: &str) -> Result<Option<Vec<u8>>> {
        match self {
            Store::Folder(root) => match fs::read(root.join(rel)) {
                Ok(b) => Ok(Some(b)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            },
            #[cfg(feature = "s3")]
            Store::Bucket(s) => Ok(s.bucket.get(&Self::key(s, rel)).await?.map(|(b, _)| b)),
        }
    }

    /// The SHA-256 of what is stored at `rel`, if anything.
    async fn sha_of(&self, rel: &str) -> Result<Option<String>> {
        match self {
            Store::Folder(root) => {
                let p = root.join(rel);
                if !p.exists() {
                    return Ok(None);
                }
                Ok(Some(sha_file(&p)?.1))
            }
            #[cfg(feature = "s3")]
            Store::Bucket(s) => Ok(s.bucket.head(&Self::key(s, rel)).await?.map(|h| {
                h.get(engine_s3::client::META_SHA256)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string()
            })),
        }
    }

    /// Names under `dir` (`objects/`, `wal/`, `backups/`), relative to it.
    async fn list(&self, dir: &str) -> Result<Vec<String>> {
        match self {
            Store::Folder(root) => {
                let mut out = Vec::new();
                let base = root.join(dir);
                if base.is_dir() {
                    walk(&base, &mut |p, _| {
                        let rel = p.strip_prefix(&base).expect("under base");
                        out.push(rel.to_string_lossy().into_owned());
                        Ok(())
                    })?;
                }
                Ok(out)
            }
            #[cfg(feature = "s3")]
            Store::Bucket(s) => {
                let pre = Self::key(s, dir);
                Ok(s.bucket
                    .list(&pre)
                    .await?
                    .into_iter()
                    .filter_map(|o| o.key.strip_prefix(&pre).map(str::to_string))
                    .collect())
            }
        }
    }

    async fn delete(&self, rel: &str) -> Result<()> {
        match self {
            Store::Folder(root) => match fs::remove_file(root.join(rel)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            },
            #[cfg(feature = "s3")]
            Store::Bucket(s) => s.bucket.delete(&Self::key(s, rel)).await,
        }
    }

    /// Remove what a killed backup or `wal-push` left under a temporary name
    /// in a folder target; how many. `wal-push` takes no lock, so only files
    /// older than [`TMP_KEPT`] go.
    fn sweep_tmp(&self, dry_run: bool) -> Result<usize> {
        let root = match self {
            Store::Folder(root) => root,
            #[cfg(feature = "s3")]
            Store::Bucket(_) => return Ok(0),
        };
        let dir = match fs::read_dir(root.join(".tmp")) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e).context("reading the target's .tmp folder"),
        };
        let mut n = 0;
        for e in dir {
            let e = e?;
            // Gone since it was listed: a push that finished.
            let Ok(meta) = e.metadata() else { continue };
            let old = meta.modified()?.elapsed().is_ok_and(|t| t > TMP_KEPT);
            if !meta.is_file() || !old {
                continue;
            }
            n += 1;
            if !dry_run {
                match fs::remove_file(e.path()) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                    _ => {}
                }
            }
        }
        Ok(n)
    }

    /// One backup or prune at a time on a folder target (a bucket target's
    /// backups run on the leader only, KIND being a leader kind).
    fn lock(&self) -> Result<Option<fs::File>> {
        match self {
            Store::Folder(root) => {
                private_dir(root)?;
                let f = fs::File::create(root.join(".lock"))?;
                if f.try_lock().is_err() {
                    bail!("another backup or prune is running on {}", root.display());
                }
                Ok(Some(f))
            }
            #[cfg(feature = "s3")]
            Store::Bucket(_) => Ok(None),
        }
    }
}

/// A backup holds the whole database: it never lies where the site is
/// served from (its output, the output's generations, its media), or a
/// request could fetch it.
fn served_outside(cfg: &Config, output: &Path, media: Option<&Path>) -> Result<()> {
    let mut served = vec![
        output.to_path_buf(),
        engine_core::generations::store(output),
    ];
    served.extend(media.map(Path::to_path_buf));
    let mut places = vec![("staging", cfg.staging.clone())];
    if let Store::Folder(p) = &cfg.to {
        places.push(("target", p.clone()));
    }
    for (what, p) in places {
        if let Some(s) = served.iter().find(|s| inside(&p, s)) {
            bail!(
                "[backup] {what} {} is inside {}, which the site serves: put backups outside it",
                p.display(),
                s.display()
            );
        }
    }
    Ok(())
}

/// Whether `p` is `dir` or under it, by its words and, where both exist,
/// by the paths links resolve to.
fn inside(p: &Path, dir: &Path) -> bool {
    fn words(p: &Path) -> PathBuf {
        let mut o = PathBuf::new();
        for c in p.components() {
            match c {
                std::path::Component::ParentDir => {
                    o.pop();
                }
                std::path::Component::CurDir => {}
                c => o.push(c),
            }
        }
        o
    }
    /// The nearest existing ancestor resolved, with the rest appended.
    fn resolved(p: &Path) -> PathBuf {
        let p = words(p);
        let mut tail = Vec::new();
        let mut at = p.as_path();
        loop {
            if let Ok(c) = fs::canonicalize(at) {
                return tail.iter().rev().fold(c, |acc, t| acc.join(t));
            }
            match (at.parent(), at.file_name()) {
                (Some(parent), Some(name)) => {
                    tail.push(name.to_os_string());
                    at = parent;
                }
                _ => return p,
            }
        }
    }
    words(p).starts_with(words(dir)) || resolved(p).starts_with(resolved(dir))
}

/// A folder target's directory: made private (0700) when the room makes it.
fn private_dir(d: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(d)
        .with_context(|| format!("{}", d.display()))
}

/// Run `f` until it ends, or until the process is told to stop (SIGTERM,
/// Ctrl-C): then `f` is dropped where it waits and this is an error, so the
/// caller still cleans up.
async fn or_stopped<T>(f: impl Future<Output = Result<T>>) -> Result<T> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    tokio::select! {
        biased;
        r = f => r,
        _ = term.recv() => bail!("stopped by a signal"),
        _ = int.recv() => bail!("stopped by a signal"),
    }
}

/// The process group of `pg_basebackup` and its WAL receiver: when the
/// backup is dropped they end before their folder is removed.
struct Group(Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
        let Some(pid) = self.0.and_then(|p| Pid::from_raw(p as i32)) else {
            return;
        };
        let _ = kill_process_group(pid, Signal::KILL);
        for _ in 0..500 {
            if test_kill_process_group(pid).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// The staging folder, held by this backup alone while the lock lives and
/// emptied of what a killed one left behind. The folder of each backup in
/// it is private, whatever the mode of this one.
fn own_staging(root: &Path) -> Result<fs::File> {
    private_dir(root)?;
    let lock = fs::File::create(root.join(".lock"))?;
    if lock.try_lock().is_err() {
        bail!("another backup is using {}", root.display());
    }
    for e in fs::read_dir(root)? {
        let e = e?;
        let name = e.file_name();
        let ours = NaiveDateTime::parse_from_str(&name.to_string_lossy(), "%Y%m%dT%H%M%SZ");
        if ours.is_ok() && e.file_type()?.is_dir() {
            fs::remove_dir_all(e.path())
                .with_context(|| format!("removing {}", e.path().display()))?;
        }
    }
    Ok(lock)
}

fn tmp_in(root: &Path) -> Result<PathBuf> {
    let d = root.join(".tmp");
    private_dir(&d)?;
    let mut r = [0u8; 8];
    getrandom::getrandom(&mut r).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(d.join(hex(&r)))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Size and SHA-256 of a file, read once.
fn sha_file(p: &Path) -> Result<(u64, String)> {
    let mut f = fs::File::open(p).with_context(|| format!("{}", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok((n, hex(&h.finalize())))
}

/// Files under `dir` (symlinks not followed), sorted, with a callback per
/// file; folders are reported with `true`.
fn walk_all(dir: &Path, f: &mut dyn FnMut(&Path, bool) -> Result<()>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .with_context(|| format!("{}", dir.display()))?
        .collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let t = e.file_type()?;
        let p = e.path();
        if t.is_dir() {
            f(&p, true)?;
            walk_all(&p, f)?;
        } else if t.is_file() {
            f(&p, false)?;
        } else if t.is_symlink() {
            engine_core::log::warn(&format!("backup: {} is a link: skipped", p.display()));
        }
    }
    Ok(())
}

fn walk(dir: &Path, f: &mut dyn FnMut(&Path, bool) -> Result<()>) -> Result<()> {
    walk_all(dir, &mut |p, is_dir| {
        if is_dir { Ok(()) } else { f(p, false) }
    })
}

// ---------------------------------------------------------------- manifest

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub id: String,
    pub started: String,
    /// The base backup's end: the earliest time it can be restored to.
    pub finished: String,
    /// The first WAL segment the base backup needs.
    pub start_wal: String,
    pub pg_version: String,
    /// The site's databases in it: its own and the users' (a base backup is
    /// the whole server, so both are there, at one point in time).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub databases: Vec<String>,
    pub dirs: Vec<Entry>,
    pub files: Vec<Entry>,
    /// The key it and its files are sealed with; none: stored plain.
    #[serde(skip)]
    pub key: Option<Arc<seal::Key>>,
}

/// A manifest that is there but can't be read, and why.
pub struct Unread {
    pub id: String,
    pub why: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    /// `db`, `media` or `public`.
    pub part: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn object(sha: &str) -> String {
    format!("{OBJECTS}{}/{sha}", &sha[..2])
}

impl Manifest {
    /// Where the content with this SHA-256 is stored.
    fn object(&self, sha: &str) -> String {
        match &self.key {
            Some(k) => k.object(sha),
            None => object(sha),
        }
    }

    /// The manifest's own name in the target.
    fn name(&self) -> String {
        let end = if self.key.is_some() { SEALED } else { "" };
        format!("{MANIFESTS}{}.json{end}", self.id)
    }

    fn finished_at(&self) -> Result<DateTime<Utc>> {
        Ok(DateTime::parse_from_rfc3339(&self.finished)
            .with_context(|| format!("backup {}: its finish time", self.id))?
            .with_timezone(&Utc))
    }
}

/// `--to`: the newest state, or a time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    Latest,
    At(DateTime<Utc>),
}

impl Target {
    pub fn parse(s: &str) -> Result<Target> {
        let s = s.trim();
        if s == "latest" {
            return Ok(Target::Latest);
        }
        if let Ok(t) = DateTime::parse_from_rfc3339(s) {
            return Ok(Target::At(t.with_timezone(&Utc)));
        }
        for f in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
            if let Ok(t) = NaiveDateTime::parse_from_str(s, f) {
                return Ok(Target::At(Utc.from_utc_datetime(&t)));
            }
        }
        bail!("--to is `latest` or a time like 2026-12-14T10:15:00Z")
    }
}

// ---------------------------------------------------------------- backup

pub struct Backup {
    cfg: Config,
    keys: Keys,
    site: PathBuf,
    db_url: String,
    /// The users database, when the site has one.
    users_url: Option<String>,
    media: Option<PathBuf>,
    output: PathBuf,
}

impl Backup {
    pub fn open(site: &Path) -> Result<Backup> {
        let (cfg, _) = builder::load_config(site)?;
        let site = fs::canonicalize(site).with_context(|| format!("{}", site.display()))?;
        let bc = Config::from_site(&site, &cfg)?
            .context("this site has no [backup] section in site.toml")?;
        let dbs = engine_db::Databases::from_site(cfg.database.as_ref())?;
        let users_url = dbs
            .as_ref()
            .and_then(|d| d.users.as_ref())
            .map(|d| d.direct().to_string());
        let db_url = dbs.map(|d| d.site.direct().to_string()).unwrap_or_default();
        #[cfg(feature = "media")]
        let media = Some(engine_media::MediaConfig::from_site(cfg.media.as_ref())?.dir_for(&site));
        #[cfg(not(feature = "media"))]
        let media = None;
        let output = site.join(&cfg.site.output);
        served_outside(&bc, &output, media.as_deref())?;
        let gens = engine_core::generations::store(&output);
        let mut read = vec![output.as_path(), gens.as_path()];
        read.extend(media.as_deref());
        seal::check_places(&bc.seal, &bc.to, &bc.staging, &read)?;
        Ok(Backup {
            keys: Keys::load(&bc.seal)?,
            cfg: bc,
            output,
            site,
            db_url,
            users_url,
            media,
        })
    }

    /// Whether the site has a `[backup]` section.
    pub fn configured(site: &Path) -> Result<bool> {
        let (cfg, _) = builder::load_config(site)?;
        Ok(Config::from_site(site, &cfg)?.is_some())
    }

    /// Keep an entry of the list of erased people beside the backups,
    /// encrypted as they are.
    #[cfg(all(feature = "admin", feature = "jobs"))]
    pub async fn keep_erasure(&self, e: &engine_auth::privacy::Erased) -> Result<()> {
        let rel = format!("{ERASURES}{}.json", e.key);
        let json = serde_json::to_vec(e)?;
        match self.keys.write() {
            Some(k) => {
                let rel = format!("{rel}{SEALED}");
                self.cfg.to.put_sealed_bytes(k, &rel, &json).await
            }
            None => self.cfg.to.put_bytes(&rel, &json).await,
        }
    }

    /// The entries kept beside the backups. One that can't be read, or is
    /// plain although backups are encrypted, is an error: passed over, its
    /// person would stay; taken, whoever can write to the target could have
    /// an account erased.
    #[cfg(all(feature = "admin", feature = "jobs"))]
    pub async fn erasures(&self, allow_plain: bool) -> Result<Vec<engine_auth::privacy::Erased>> {
        let mut all = Vec::new();
        for name in self.cfg.to.list(ERASURES).await? {
            let rel = format!("{ERASURES}{name}");
            let Some(mut b) = self.cfg.to.get_bytes(&rel).await? else {
                continue;
            };
            if name.ends_with(SEALED) {
                b = self.keys.open_bytes(&rel, &b)?.0;
            } else if self.keys.encrypts() && !allow_plain {
                bail!(
                    "{rel} is not encrypted and [backup] encrypt is on: --allow-plain takes it, \
                     for an entry from before"
                );
            }
            all.push(serde_json::from_slice(&b).with_context(|| rel)?);
        }
        Ok(all)
    }

    /// The list of erased people is never pruned, so after a change of the
    /// backup key its entries are encrypted again with the new one: else they
    /// would need the old key for ever.
    async fn reseal_erasures(&self) -> Result<()> {
        let Some(key) = self.keys.write().filter(|_| self.keys.has_earlier()) else {
            return Ok(());
        };
        for name in self.cfg.to.list(ERASURES).await? {
            let rel = format!("{ERASURES}{name}");
            if !name.ends_with(SEALED) {
                continue;
            }
            if let Some(b) = self.cfg.to.get_bytes(&rel).await? {
                let (plain, with) = self.keys.open_bytes(&rel, &b)?;
                if !with.same_as(key) {
                    self.cfg.to.put_sealed_bytes(key, &rel, &plain).await?;
                }
            }
        }
        Ok(())
    }

    /// Why a scheduled backup should not run now: the disk past the
    /// watermark where it writes or where the site publishes (D039).
    fn refusal(&self) -> Option<String> {
        let mut at = vec![self.output.clone(), self.cfg.staging.clone()];
        if let Store::Folder(p) = &self.cfg.to {
            at.push(p.clone());
        }
        at.iter()
            .find(|p| engine_core::storage::room(p).is_some_and(|r| r.past_watermark()))
            .map(|p| format!("the disk holding {} is past the watermark", p.display()))
    }

    pub async fn run(&self) -> Result<String> {
        if self.db_url.is_empty() {
            bail!("engine backup needs the site's database ([database] url)");
        }
        if let Some(why) = self.refusal() {
            bail!("backup refused: {why}");
        }
        let databases = self.databases().await?;
        let _lock = self.cfg.to.lock()?;
        let started = Utc::now();
        let id = started.format("%Y%m%dT%H%M%SZ").to_string();
        // A plain folder target stages inside itself, so files move in by
        // rename. An encrypted one never holds a plain file, not for a moment.
        let stage_root = match &self.cfg.to {
            Store::Folder(root) if !self.keys.encrypts() => root.join(".staging"),
            _ => self.cfg.staging.clone(),
        };
        let _staging = own_staging(&stage_root)?;
        let stage = stage_root.join(&id);
        private_dir(&stage)?;
        let result = or_stopped(self.run_in(&id, started, &stage, databases)).await;
        match (fs::remove_dir_all(&stage), result) {
            (Ok(()), r) => r,
            (Err(e), Ok(r)) => Err(e).with_context(|| {
                format!("{r}\nbut its plain files are still in {}", stage.display())
            }),
            (Err(e), Err(r)) => Err(r.context(format!(
                "plain files of a failed backup are still in {} ({e})",
                stage.display()
            ))),
        }
    }

    /// The names of the site's databases. A base backup copies one server,
    /// so a users database on another one would be missing from it: refused.
    async fn databases(&self) -> Result<Vec<String>> {
        let mut servers = Vec::new();
        let mut names = Vec::new();
        for url in std::iter::once(&self.db_url).chain(&self.users_url) {
            let mut c = engine_db::DbConfig::new(url.clone());
            c.max_connections = 1;
            let db = engine_db::Db::connect(&c).await?;
            let (server, name): (i64, String) = engine_db::query(
                "SELECT system_identifier, current_database()::text FROM pg_control_system()",
            )
            .fetch_one(&db)
            .await
            .context("asking which server a database is on")?;
            db.close().await;
            servers.push(server);
            names.push(name);
        }
        if servers.iter().any(|s| *s != servers[0]) {
            bail!(
                "backup refused: users_url is on another PostgreSQL server than url, so a backup \
                 of the site's server would hold no accounts; keep both databases on one server"
            );
        }
        Ok(names)
    }

    async fn run_in(
        &self,
        id: &str,
        started: DateTime<Utc>,
        stage: &Path,
        databases: Vec<String>,
    ) -> Result<String> {
        let db = stage.join("db");
        self.base_backup(&db, id).await?;
        let finished = Utc::now();
        if fs::read_dir(db.join("pg_tblspc"))
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
        {
            bail!(
                "the database uses tablespaces of its own: engine backup takes the default one only"
            );
        }
        let label =
            fs::read_to_string(db.join("backup_label")).context("the base backup's label")?;
        let start_wal = label
            .lines()
            .find_map(|l| l.strip_prefix("START WAL LOCATION:"))
            .and_then(|l| l.split("(file ").nth(1))
            .map(|f| f.trim_end_matches(')').trim().to_string())
            .context("the base backup's label has no start WAL file")?;
        let pg_version = fs::read_to_string(db.join("PG_VERSION"))?
            .trim()
            .to_string();
        let mut m = Manifest {
            format: 1,
            id: id.to_string(),
            started: started.to_rfc3339_opts(SecondsFormat::Millis, true),
            finished: finished.to_rfc3339_opts(SecondsFormat::Millis, true),
            start_wal,
            pg_version,
            databases,
            dirs: Vec::new(),
            files: Vec::new(),
            key: self.keys.write().cloned(),
        };
        // What the target holds already (one listing, not a request per file).
        let mut have: HashSet<String> = self.cfg.to.list(OBJECTS).await?.into_iter().collect();
        let (mut added, mut bytes) = (0usize, 0u64);
        let write = m.key.clone();
        let mut sealed = write
            .as_ref()
            .map(|k| seal::Puts::new(&self.cfg.to, k, &self.cfg.staging));
        let mut parts: Vec<(&str, PathBuf, bool)> = vec![("db", db.clone(), true)];
        if let Some(m) = &self.media
            && m.is_dir()
        {
            parts.push(("media", m.clone(), false));
        }
        // The current generation (`public` is a link to it).
        if let Ok(p) = fs::canonicalize(&self.output)
            && p.is_dir()
        {
            parts.push(("public", p, false));
        }
        for (part, dir, take) in parts {
            let mut files = Vec::new();
            walk_all(&dir, &mut |p, is_dir| {
                let rel = p
                    .strip_prefix(&dir)
                    .expect("under dir")
                    .to_string_lossy()
                    .into_owned();
                if is_dir {
                    m.dirs.push(Entry {
                        part: part.into(),
                        path: rel,
                        size: 0,
                        sha256: String::new(),
                    });
                } else {
                    files.push((rel, p.to_path_buf()));
                }
                Ok(())
            })?;
            for (rel, p) in files {
                // Between files, a signal may stop the backup (or_stopped).
                tokio::task::yield_now().await;
                let (size, sha) = sha_file(&p)?;
                let key = m.object(&sha);
                // Files with the same bytes (the template databases') go once.
                if have.insert(key[OBJECTS.len()..].to_string()) {
                    let to = &self.cfg.to;
                    match &mut sealed {
                        Some(s) => s.put(&key, &p, &sha).await?,
                        None => to.put_file(&key, &p, &sha, take).await?,
                    }
                    added += 1;
                    bytes += size;
                }
                m.files.push(Entry {
                    part: part.into(),
                    path: rel,
                    size,
                    sha256: sha,
                });
            }
        }
        if let Some(s) = &mut sealed {
            s.finish()?;
        }
        let json = serde_json::to_vec_pretty(&m)?;
        match &m.key {
            Some(k) => self.cfg.to.put_sealed_bytes(k, &m.name(), &json).await?,
            None => self.cfg.to.put_bytes(&m.name(), &json).await?,
        }
        Ok(format!(
            "backup {id}: {} file(s), {added} new ({} MiB) in {}{}; restorable from {}",
            m.files.len(),
            bytes >> 20,
            self.cfg.to.describe(),
            if m.key.is_some() { ", encrypted" } else { "" },
            m.finished
        ))
    }

    /// `pg_basebackup` (plain format, WAL streamed alongside), at a lower
    /// CPU priority. The password goes in the environment, never on the
    /// command line.
    async fn base_backup(&self, dir: &Path, id: &str) -> Result<()> {
        let (url, password) = split_password(&self.db_url);
        let mut c = Command::new("nice");
        c.args([
            "-n",
            "10",
            "pg_basebackup",
            "--no-password",
            "-Fp",
            "-X",
            "stream",
        ])
        .arg("-D")
        .arg(dir)
        .arg(format!("--label=engine-{id}"))
        .arg(if self.cfg.fast_checkpoint {
            "--checkpoint=fast"
        } else {
            "--checkpoint=spread"
        })
        .arg("-d")
        .arg(&url);
        // Files that are copied to the target and then removed need no sync.
        if self.keys.encrypts() || !matches!(self.cfg.to, Store::Folder(_)) {
            c.arg("--no-sync");
        }
        if let Some(r) = &self.cfg.max_rate {
            c.arg(format!("--max-rate={r}"));
        }
        if let Some(p) = password {
            c.env("PGPASSWORD", p);
        }
        let child = c
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("running pg_basebackup (is it on PATH?)")?;
        let mut group = Group(Some(child.id()));
        let out = tokio::task::spawn_blocking(move || child.wait_with_output())
            .await
            .context("waiting for pg_basebackup")??;
        group.0 = None;
        if !out.status.success() {
            bail!(
                "pg_basebackup failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    /// Every backup's manifest; an error if one can't be read.
    pub async fn manifests(&self) -> Result<Vec<Manifest>> {
        let (all, unread) = self.survey().await?;
        if let Some(u) = unread.first() {
            bail!("backup {}: {}", u.id, u.why);
        }
        Ok(all)
    }

    /// The backups in the target, and those whose manifest can't be read (a
    /// key that isn't set, changed bytes).
    pub async fn survey(&self) -> Result<(Vec<Manifest>, Vec<Unread>)> {
        let (mut all, mut unread) = (Vec::new(), Vec::new());
        let mut names = self.cfg.to.list(MANIFESTS).await?;
        names.sort();
        for n in names {
            let sealed = n.strip_suffix(SEALED);
            let Some(id) = sealed.unwrap_or(&n).strip_suffix(".json") else {
                continue;
            };
            let rel = format!("{MANIFESTS}{n}");
            let Some(b) = self.cfg.to.get_bytes(&rel).await? else {
                continue;
            };
            let read = || -> Result<Manifest> {
                let (b, key) = if sealed.is_some() {
                    let (b, key) = self.keys.open_bytes(&rel, &b)?;
                    (b, Some(key))
                } else {
                    (b, None)
                };
                let mut m: Manifest =
                    serde_json::from_slice(&b).with_context(|| format!("backup manifest {n}"))?;
                m.key = key;
                // It goes into the restored postgresql.auto.conf.
                if m.id != id || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    bail!("backup manifest {n} is not the one of backup {id}");
                }
                Ok(m)
            };
            match read() {
                Ok(m) => all.push(m),
                Err(e) => unread.push(Unread {
                    id: id.to_string(),
                    why: format!("{e:#}"),
                }),
            }
        }
        Ok((all, unread))
    }

    pub async fn wal_push(&self, path: &Path) -> Result<()> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| wal_name(n))
            .with_context(|| format!("{} is not a WAL file", path.display()))?;
        let rel = format!("{WAL}{name}");
        let (_, sha) = sha_file(path)?;
        let to = &self.cfg.to;
        let there = to.sha_of(&rel).await?;
        if there.as_ref().is_some_and(|s| *s != sha) {
            bail!("{rel} is archived already with other bytes: not overwritten");
        }
        let staging = &self.cfg.staging;
        let sealed = format!("{rel}{SEALED}");
        // Looked for with encryption off too: it may have been on.
        match to.sealed_is(&self.keys, &sealed, &sha, staging).await? {
            // Archived already (PostgreSQL retries after a crash).
            Some(true) => return Ok(()),
            Some(false) => bail!("{sealed} is archived already with other bytes: not overwritten"),
            None => {}
        }
        match self.keys.write() {
            Some(k) => {
                let mut puts = seal::Puts::new(to, k, staging);
                puts.put(&sealed, path, &sha).await?;
                puts.finish()
            }
            None if there.is_some() => Ok(()),
            None => to.put_file(&rel, path, &sha, false).await,
        }
    }

    pub async fn wal_fetch(&self, name: &str, dest: &Path, allow_plain: bool) -> Result<bool> {
        if !wal_name(name) {
            bail!("{name} is not a WAL file name");
        }
        let rel = format!("{WAL}{name}");
        let to = &self.cfg.to;
        let sealed = format!("{rel}{SEALED}");
        if to.get_sealed(&self.keys, &sealed, dest).await?.is_some() {
            return Ok(true);
        }
        if self.keys.encrypts() && !allow_plain {
            if to.sha_of(&rel).await?.is_none() {
                return Ok(false);
            }
            // The base backup brings the history of its own timeline.
            if name.ends_with(".history") {
                eprintln!("engine backup wal-fetch: {rel} is not encrypted: not used");
                return Ok(false);
            }
            bail!(
                "{rel} is not encrypted and [backup] encrypt is on: not used (--allow-plain \
                 takes it, for an unencrypted backup from before)"
            );
        }
        Ok(to.get_file(&rel, dest).await?.is_some())
    }

    pub async fn prune(&self, dry_run: bool) -> Result<String> {
        let _lock = self.cfg.to.lock()?;
        let all = self.manifests().await?;
        let keep = kept(&all, self.cfg.keep_daily, self.cfg.keep_weekly)?;
        let mut used: HashSet<String> = HashSet::new();
        let mut oldest_wal: Option<&str> = None;
        let mut dropped = 0;
        for m in &all {
            if keep.contains(&m.id) {
                used.extend(
                    m.files
                        .iter()
                        .map(|f| m.object(&f.sha256)[OBJECTS.len()..].to_string()),
                );
                if oldest_wal.is_none_or(|w| m.start_wal[8..] < w[8..]) {
                    oldest_wal = Some(&m.start_wal);
                }
            } else {
                dropped += 1;
                if !dry_run {
                    self.cfg.to.delete(&m.name()).await?;
                }
            }
        }
        let mut objects = 0;
        for o in self.cfg.to.list(OBJECTS).await? {
            if !used.contains(&o) {
                objects += 1;
                if !dry_run {
                    self.cfg.to.delete(&format!("{OBJECTS}{o}")).await?;
                }
            }
        }
        // WAL from before the oldest kept base backup is needed by none.
        // Timeline history files are tiny and always kept.
        let mut wal = 0;
        if let Some(oldest) = oldest_wal {
            for w in self.cfg.to.list(WAL).await? {
                let name = w.strip_suffix(SEALED).unwrap_or(&w);
                if name.len() >= 24 && !name.ends_with(".history") && name[8..24] < oldest[8..24] {
                    wal += 1;
                    if !dry_run {
                        self.cfg.to.delete(&format!("{WAL}{w}")).await?;
                    }
                }
            }
        }
        let left = self.cfg.to.sweep_tmp(dry_run)?;
        if !dry_run {
            self.reseal_erasures().await?;
        }
        Ok(format!(
            "prune{}: {} backup(s) kept, {dropped} removed; {objects} file(s) and {wal} WAL segment(s) no longer needed{}",
            if dry_run { " (dry run)" } else { "" },
            keep.len(),
            if left > 0 {
                format!("; {left} unfinished file(s) left behind")
            } else {
                String::new()
            }
        ))
    }

    pub async fn restore(
        &self,
        to: Target,
        into: &Path,
        engine: &Path,
        allow_plain: bool,
    ) -> Result<String> {
        if into.exists() && fs::read_dir(into)?.next().is_some() {
            bail!("{} is not empty", into.display());
        }
        let (all, unread) = self.survey().await?;
        let only_sealed = self.keys.encrypts() && !allow_plain;
        let m = choose(&all, &unread, to, only_sealed)?;
        fs::create_dir_all(into)?;
        let into = fs::canonicalize(into)?;
        for part in ["db", "media", "public"] {
            fs::create_dir_all(into.join(part))?;
        }
        set_mode(&into.join("db"), 0o700)?;
        for d in &m.dirs {
            let p = into.join(safe(&d.part)?).join(safe(&d.path)?);
            fs::create_dir_all(&p)?;
            if d.part == "db" {
                set_mode(&p, 0o700)?;
            }
        }
        for f in &m.files {
            let p = into.join(safe(&f.part)?).join(safe(&f.path)?);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent)?;
            }
            let from = m.object(&f.sha256);
            let got = match &m.key {
                Some(_) => self.cfg.to.get_sealed(&self.keys, &from, &p).await,
                None => self.cfg.to.get_file(&from, &p).await,
            }
            .with_context(|| format!("{}/{}", f.part, f.path))?;
            match got {
                Some((size, sha)) if size == f.size && sha == f.sha256 => {}
                Some(_) => bail!("{}/{}: its bytes don't match the manifest", f.part, f.path),
                None => bail!("{}/{}: missing from the backup", f.part, f.path),
            }
            if f.part == "db" {
                set_mode(&p, 0o600)?;
            }
        }
        let files: Vec<PathBuf> = m
            .files
            .iter()
            .map(|f| into.join(&f.part).join(&f.path))
            .collect();
        seal::sync_files(&files.iter().map(PathBuf::as_path).collect::<Vec<_>>())?;
        // Point-in-time recovery: replay the archived WAL up to the time.
        let db = into.join("db");
        fs::write(db.join("recovery.signal"), "")?;
        let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let mut conf = format!(
            "\n# engine backup restore: backup {} {}\nrestore_command = {}\nrecovery_target_timeline = 'latest'\n\
             recovery_target_action = 'promote'\n# Archiving starts again when you set it back on.\narchive_mode = 'off'\n",
            m.id,
            match to {
                Target::Latest => "to the newest archived WAL".to_string(),
                Target::At(t) => format!("to {}", t.to_rfc3339()),
            },
            q(&format!(
                "{} backup wal-fetch --site {}{} %f %p",
                shell_word(&engine.to_string_lossy()),
                shell_word(&self.site.to_string_lossy()),
                if allow_plain && m.key.is_none() {
                    " --allow-plain"
                } else {
                    ""
                }
            )),
        );
        if let Target::At(t) = to {
            conf.push_str(&format!(
                "recovery_target_time = {}\n",
                // PostgreSQL's timestamptz input, not RFC 3339's `T`/`Z`.
                q(&t.format("%Y-%m-%d %H:%M:%S%.6f+00").to_string())
            ));
        }
        let mut f = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(db.join("postgresql.auto.conf"))?;
        f.write_all(conf.as_bytes())?;
        f.sync_all()?;
        set_mode(&db.join("postgresql.auto.conf"), 0o600)?;
        let size: u64 = m.files.iter().map(|f| f.size).sum();
        Ok(format!(
            "restored backup {} ({} file(s), {} MiB, checked against its manifest{}) into {}\n\
             start PostgreSQL {} on {} : it replays the archived WAL {} and opens for writes",
            m.id,
            m.files.len(),
            size >> 20,
            if m.databases.is_empty() {
                String::new()
            } else {
                format!("; database(s) {}", m.databases.join(" and "))
            },
            into.display(),
            m.pg_version,
            db.display(),
            match to {
                Target::Latest => "to the end".to_string(),
                Target::At(t) => format!("up to {}", t.to_rfc3339()),
            }
        ))
    }
}

/// The backup a restore starts from. One that can't be read or used is
/// never passed over in silence for an older one.
fn choose<'a>(
    all: &'a [Manifest],
    unread: &[Unread],
    to: Target,
    only_sealed: bool,
) -> Result<&'a Manifest> {
    let by_time = |id: &str| match to {
        Target::Latest => true,
        // An id is the backup's start.
        Target::At(t) => id <= t.format("%Y%m%dT%H%M%SZ").to_string().as_str(),
    };
    let best = pick(all, to);
    let newest = best.as_ref().map(|m| m.id.as_str()).unwrap_or("");
    if let Some(u) = unread
        .iter()
        .rev()
        .find(|u| by_time(&u.id) && u.id.as_str() > newest)
    {
        bail!(
            "backup {} would be the one to restore, but it can't be read: {}",
            u.id,
            u.why
        );
    }
    let m = best?;
    if only_sealed && m.key.is_none() {
        bail!(
            "backup {} is not encrypted and [backup] encrypt is on: nothing proves who wrote it. \
             If it is yours from before, restore it with --allow-plain",
            m.id
        );
    }
    Ok(m)
}

/// The backup to start from: the newest one finished by the time.
fn pick(all: &[Manifest], to: Target) -> Result<&Manifest> {
    let mut best = None;
    for m in all {
        let ok = match to {
            Target::Latest => true,
            Target::At(t) => m.finished_at()? <= t,
        };
        if ok && best.is_none_or(|b: &Manifest| b.id < m.id) {
            best = Some(m);
        }
    }
    best.context("no backup finished by that time")
}

/// The ids to keep: the newest; the newest of each of the last
/// `daily` days that have a backup; the same for `weekly` ISO weeks.
fn kept(all: &[Manifest], daily: u32, weekly: u32) -> Result<HashSet<String>> {
    let mut by_day: BTreeMap<String, &str> = BTreeMap::new();
    let mut by_week: BTreeMap<(i32, u32), &str> = BTreeMap::new();
    let mut keep = HashSet::new();
    for m in all {
        let t = m.finished_at()?;
        let day = t.format("%Y-%m-%d").to_string();
        let w = t.iso_week();
        let slot = by_day.entry(day).or_insert(&m.id);
        if *slot < m.id.as_str() {
            *slot = &m.id;
        }
        let slot = by_week.entry((w.year(), w.week())).or_insert(&m.id);
        if *slot < m.id.as_str() {
            *slot = &m.id;
        }
    }
    keep.extend(
        by_day
            .values()
            .rev()
            .take(daily as usize)
            .map(|s| s.to_string()),
    );
    keep.extend(
        by_week
            .values()
            .rev()
            .take(weekly as usize)
            .map(|s| s.to_string()),
    );
    if let Some(m) = all.iter().max_by(|a, b| a.id.cmp(&b.id)) {
        keep.insert(m.id.clone());
    }
    Ok(keep)
}

/// A WAL segment, timeline history, backup history or partial segment
/// name: never a path.
fn wal_name(n: &str) -> bool {
    (8..=64).contains(&n.len())
        && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
        && !n.starts_with('.')
        && !n.contains("..")
        && !n.ends_with(SEALED)
}

/// `every`: like `12h` or `1d`.
fn span(s: &str) -> Result<Duration> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = n
        .parse()
        .with_context(|| format!("`{s}` is not like `6h` or `1d`"))?;
    let secs = match unit {
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86_400,
        _ => bail!("`{s}` is not like `6h` or `1d`"),
    };
    if !(900..=31 * 86_400).contains(&secs) {
        bail!("`{s}` must be between 15 minutes and a month");
    }
    Ok(Duration::from_secs(secs))
}

/// A manifest path that stays inside its folder.
fn safe(p: &str) -> Result<&Path> {
    let path = Path::new(p);
    if path.is_absolute()
        || path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        bail!("the manifest names {p}: not a path inside the backup");
    }
    Ok(path)
}

fn set_mode(p: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode))
        .with_context(|| format!("{}", p.display()))
}

/// A word for PostgreSQL's `sh -c` of `restore_command`.
fn shell_word(s: &str) -> String {
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/._-+=:".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// `postgres://user:pass@host/db` → the URL without the password, and
/// the password (percent-decoded).
fn split_password(url: &str) -> (String, Option<String>) {
    let Some((scheme, rest)) = url.split_once("://") else {
        return (url.to_string(), None);
    };
    let auth_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (auth, tail) = rest.split_at(auth_end);
    let Some((user_pass, host)) = auth.rsplit_once('@') else {
        return (url.to_string(), None);
    };
    let Some((user, pass)) = user_pass.split_once(':') else {
        return (url.to_string(), None);
    };
    (
        format!("{scheme}://{user}@{host}{tail}"),
        Some(percent_decode(pass)),
    )
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn man(id: &str, finished: &str) -> Manifest {
        Manifest {
            format: 1,
            id: id.into(),
            started: finished.into(),
            finished: finished.into(),
            start_wal: "000000010000000000000002".into(),
            pg_version: "17".into(),
            databases: Vec::new(),
            dirs: vec![],
            files: vec![],
            key: None,
        }
    }

    fn site(backup: &str) -> SiteConfig {
        toml::from_str(&format!("[site]\nname = 'x'\n[backup]\n{backup}")).unwrap()
    }

    #[test]
    fn config_from_site_toml() {
        let c = Config::from_site(Path::new("/srv/x"), &site("target = 'b'\nevery = '1d'"))
            .unwrap()
            .unwrap();
        assert!(matches!(&c.to, Store::Folder(p) if p == Path::new("/srv/x/b")));
        assert_eq!(c.every, Some(Duration::from_secs(86_400)));
        assert_eq!((c.keep_daily, c.keep_weekly), (7, 4));
        assert_eq!(c.staging, Path::new("/srv/x/.backup-staging"));
        let err = |b: &str| Config::from_site(Path::new("/x"), &site(b)).is_err();
        assert!(err("target = 'b'\nevery = '5m'"), "too often");
        assert!(err("target = 'b'\nmax_rate = '1G; rm'"));
        assert!(err("target = 'b'\nbucket = 'x'"), "a bucket needs s3");
        assert!(err("target = 'b'\nkeep = 3"), "unknown key");
        #[cfg(feature = "jobs")]
        {
            let s = schedules(Path::new("/x"), &site("target = 'b'\nevery = '12h'")).unwrap();
            assert_eq!(s.len(), 1);
            assert_eq!(
                (s[0].kind.as_str(), s[0].every),
                (KIND, Duration::from_secs(43_200))
            );
            assert!(
                schedules(Path::new("/x"), &site("target = 'b'"))
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn passwords_leave_the_url() {
        let (u, p) = split_password("postgres://eng:p%40ss@db:5432/site?sslmode=require");
        assert_eq!(u, "postgres://eng@db:5432/site?sslmode=require");
        assert_eq!(p.as_deref(), Some("p@ss"));
        assert_eq!(split_password("postgres://eng@db/x").1, None);
    }

    #[test]
    fn targets() {
        assert_eq!(Target::parse("latest").unwrap(), Target::Latest);
        let a = Target::parse("2026-12-14T10:15:00Z").unwrap();
        assert_eq!(a, Target::parse("2026-12-14 10:15:00").unwrap());
        assert_eq!(a, Target::parse("2026-12-14T11:15:00+01:00").unwrap());
        assert!(Target::parse("yesterday").is_err());
    }

    #[test]
    fn picks_the_newest_finished_by_the_time() {
        let all = [
            man("20261212T010000Z", "2026-12-12T01:05:00Z"),
            man("20261213T010000Z", "2026-12-13T01:05:00Z"),
        ];
        let at = |s| pick(&all, Target::parse(s).unwrap()).map(|m| m.id.clone());
        assert_eq!(at("2026-12-13T01:04:00Z").unwrap(), "20261212T010000Z");
        assert_eq!(at("2026-12-13T02:00:00Z").unwrap(), "20261213T010000Z");
        assert_eq!(at("latest").unwrap(), "20261213T010000Z");
        assert!(at("2026-12-12T01:00:00Z").is_err());
    }

    #[test]
    fn retention_keeps_days_and_weeks() {
        // Two a day for 20 days.
        let mut all = Vec::new();
        for d in 1..=20 {
            for h in [1, 13] {
                all.push(man(
                    &format!("202612{d:02}T{h:02}0000Z"),
                    &format!("2026-12-{d:02}T{h:02}:05:00Z"),
                ));
            }
        }
        let k = kept(&all, 3, 2).unwrap();
        // Days 18-20 (13:00) and the newest of this ISO week and the last.
        assert!(k.contains("20261220T130000Z") && k.contains("20261218T130000Z"));
        assert!(!k.contains("20261218T010000Z") && !k.contains("20261217T130000Z"));
        assert!(k.contains("20261213T130000Z"), "Sunday of the week before");
        assert_eq!(k.len(), 4);
        assert_eq!(kept(&all, 0, 0).unwrap().len(), 1, "the newest always");
    }

    #[test]
    fn names_and_paths_stay_inside() {
        assert!(wal_name("000000010000000000000002"));
        assert!(wal_name("00000002.history"));
        assert!(wal_name("000000010000000000000002.00000028.backup"));
        assert!(!wal_name("../etc/passwd") && !wal_name("a/b"));
        assert!(safe("base/1/1259").is_ok());
        assert!(safe("../x").is_err() && safe("/etc").is_err());
    }

    #[tokio::test]
    async fn a_folder_store_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::Folder(d.path().join("t"));
        let src = d.path().join("src");
        fs::write(&src, b"hello").unwrap();
        let (_, sha) = sha_file(&src).unwrap();
        s.put_file(&object(&sha), &src, &sha, false).await.unwrap();
        assert!(src.exists(), "copied, not taken");
        assert_eq!(
            s.list(OBJECTS).await.unwrap(),
            vec![object(&sha)[OBJECTS.len()..].to_string()]
        );
        let out = d.path().join("out");
        let (n, got) = s.get_file(&object(&sha), &out).await.unwrap().unwrap();
        assert_eq!((n, got), (5, sha.clone()));
        assert_eq!(s.sha_of(&object(&sha)).await.unwrap(), Some(sha.clone()));
        s.delete(&object(&sha)).await.unwrap();
        assert!(s.get_file(&object(&sha), &out).await.unwrap().is_none());
        let _l = s.lock().unwrap();
        assert!(s.lock().is_err(), "one at a time");
    }

    /// The folder a backup is written to, and what is in it, is the
    /// backup user's alone.
    #[tokio::test]
    async fn a_folder_target_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("t");
        let s = Store::Folder(root.clone());
        let src = d.path().join("src");
        fs::write(&src, b"rows").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o644)).unwrap();
        let (_, sha) = sha_file(&src).unwrap();
        s.put_file(&object(&sha), &src, &sha, false).await.unwrap();
        s.put_bytes("backups/x.json", b"{}").await.unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join(object(&sha))), 0o600);
        assert_eq!(mode(&root.join("backups/x.json")), 0o600);
    }

    /// A prune removes unfinished files of more than a day, not one that may
    /// still be written.
    #[test]
    fn a_prune_sweeps_old_unfinished_files() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::Folder(d.path().into());
        assert_eq!(s.sweep_tmp(false).unwrap(), 0, "no .tmp yet");
        let file = |hours: u64| {
            let p = tmp_in(d.path()).unwrap();
            let f = fs::File::create(&p).unwrap();
            let then = std::time::SystemTime::now() - Duration::from_secs(hours * 3600);
            f.set_modified(then).unwrap();
            p
        };
        let (new, old) = (file(23), file(25));
        assert_eq!(s.sweep_tmp(true).unwrap(), 1);
        assert!(old.exists(), "a dry run removes nothing");
        assert_eq!(s.sweep_tmp(false).unwrap(), 1);
        assert!(new.exists() && !old.exists());
    }

    /// Only a schedule that needs a key and has none is warned about.
    #[cfg(feature = "jobs")]
    #[test]
    fn scheduled_backups_without_a_key_are_named() {
        let d = tempfile::tempdir().unwrap();
        let why = |rest: &str| no_key(d.path(), &site(&format!("target = \"b\"\n{rest}")));
        let gone = "encrypt = true\nkey_file = \"gone.key\"";
        let e = why(&format!("every = \"1d\"\n{gone}")).unwrap();
        assert!(e.contains("gone.key"), "{e}");
        assert!(why(gone).is_none(), "no schedule");
        assert!(why("every = \"1d\"").is_none(), "not encrypted");
    }

    /// A target or staging folder inside what the site serves is refused.
    #[test]
    fn backups_never_lie_where_the_site_is_served() {
        let d = tempfile::tempdir().unwrap();
        let site = d.path();
        let output = site.join("public");
        fs::create_dir_all(site.join(".public.gen/7/backups")).unwrap();
        std::os::unix::fs::symlink(".public.gen/7", &output).unwrap();
        let media = site.join("media");
        let with = |to: &str, staging: &str| Config {
            to: Store::Folder(site.join(to)),
            every: None,
            keep_daily: 7,
            keep_weekly: 4,
            fast_checkpoint: false,
            max_rate: None,
            staging: site.join(staging),
            seal: Default::default(),
        };
        let ok = |to: &str, staging: &str| {
            served_outside(&with(to, staging), &output, Some(&media)).is_ok()
        };
        assert!(ok("../backups", ".backup-staging"));
        assert!(ok("backups", ".backup-staging"));
        assert!(!ok("public/backups", ".backup-staging"));
        assert!(!ok("public", ".backup-staging"));
        assert!(!ok("x/../public/b", ".backup-staging"));
        assert!(!ok(".public.gen/7/backups", ".backup-staging"));
        assert!(!ok("media/b", ".backup-staging"));
        assert!(!ok("backups", "public/stage"));
    }
}
