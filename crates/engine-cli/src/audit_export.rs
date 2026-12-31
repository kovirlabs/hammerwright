//! The audit log's export to a SIEM (docs: "Model lifecycle", "Exporting
//! to a SIEM"): `engine audit export`, the push job of `[audit.export]`,
//! and what `engine doctor` and the health detail say about it. The
//! formats, the read horizon and the push's state are engine-lifecycle's
//! (`export.rs`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use engine_core::config::SiteConfig;
use engine_db::Db;
use engine_lifecycle::audit::{AuditConfig, Filter};
use engine_lifecycle::export::{self, Format, Status};

const SECTION: &str = "[audit.export]";

/// `[audit]`, checked: no secret in `[audit.export]`, and a URL the
/// signature may be sent to.
pub(crate) fn config(cfg: &SiteConfig) -> Result<AuditConfig> {
    if let Some(t) = cfg
        .audit
        .as_ref()
        .and_then(|a| a.get("export"))
        .and_then(|e| e.as_table())
    {
        engine_core::config::refuse_secret_settings(
            SECTION,
            t,
            &["secret_env", "secret_credential"],
            "put the signing secret in an environment variable (secret_env) or in \
             `engine credentials` (secret_credential)",
        )
        .map_err(anyhow::Error::msg)?;
    }
    let c = AuditConfig::from_site(cfg.audit.as_ref())?;
    #[cfg(feature = "jobs")]
    if let Some(e) = &c.export {
        push::check(e)?;
    }
    Ok(c)
}

/// How entries name the site: its public address without the scheme.
fn site_label(public_url: &str) -> String {
    let u = public_url.trim_end_matches('/');
    u.split_once("://").map_or(u, |(_, rest)| rest).to_string()
}

/// `engine audit export`.
#[derive(clap::Args)]
pub struct ExportArgs {
    #[command(flatten)]
    site: crate::SiteArg,
    /// json (JSON Lines) or cef.
    #[arg(long, default_value = "json", value_parser = parse_format)]
    format: Format,
    /// Append to this file instead of writing to stdout.
    #[arg(long, short)]
    output: Option<PathBuf>,
    /// Only entries after this id (the cursor a former run printed).
    #[arg(long, conflicts_with = "cursor_file")]
    after: Option<i64>,
    /// Keep the cursor in this file: read at the start (a missing file is
    /// the log's beginning), replaced once everything is written.
    #[arg(long)]
    cursor_file: Option<PathBuf>,
    /// How many seconds to wait for changes being saved right now. If one
    /// is still open then, the export ends before it.
    #[arg(long, default_value_t = 10)]
    wait: u64,
    /// A content type or model.
    #[arg(long = "type")]
    object_type: Option<String>,
    /// An item's or row's id (with --type).
    #[arg(long)]
    id: Option<String>,
    /// Part of the actor's name (an email).
    #[arg(long)]
    actor: Option<String>,
    /// admin, api, console, cli, app, job, system...
    #[arg(long)]
    actor_kind: Option<String>,
    /// create, update, delete, publish, unpublish.
    #[arg(long)]
    action: Option<String>,
    #[arg(long)]
    request_id: Option<String>,
    /// One bulk action or import.
    #[arg(long)]
    batch: Option<String>,
    /// From this day (YYYY-MM-DD, UTC), inclusive.
    #[arg(long)]
    since: Option<String>,
    /// Up to this day, inclusive.
    #[arg(long)]
    until: Option<String>,
}

fn parse_format(s: &str) -> std::result::Result<Format, String> {
    [Format::Json, Format::Cef]
        .into_iter()
        .find(|f| f.as_str() == s)
        .ok_or_else(|| "json or cef".to_string())
}

pub fn export_cmd(a: ExportArgs) -> Result<()> {
    let after = match (&a.after, &a.cursor_file) {
        (Some(n), _) => *n,
        (None, Some(f)) => read_cursor(f)?,
        (None, None) => 0,
    };
    let (cfg, _) = engine_core::builder::load_config(&a.site.site)?;
    let public_url = std::env::var("ENGINE_PUBLIC_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| cfg.site.base_url.clone());
    let label = site_label(&public_url);
    let filter = Filter {
        actor_kind: a.actor_kind,
        actor: a.actor,
        action: a.action,
        object_type: a.object_type,
        object_id: a.id,
        request_id: a.request_id,
        since: a.since,
        until: a.until,
        batch: a.batch,
    };
    let c = crate::db::connect(&a.site.site)?;
    c.ensure_migrated()?;
    let mut file = a.output.as_deref().map(append_to).transpose()?;
    let run = async {
        match &mut file {
            Some(f) => {
                let mut w = std::io::BufWriter::new(&mut *f);
                let r = write_entries(
                    &c.db,
                    &filter,
                    after,
                    Duration::from_secs(a.wait),
                    a.format,
                    &label,
                    &mut w,
                )
                .await;
                drop(w);
                // On the disk before the cursor says so.
                f.sync_data()?;
                r
            }
            None => {
                write_entries(
                    &c.db,
                    &filter,
                    after,
                    Duration::from_secs(a.wait),
                    a.format,
                    &label,
                    &mut std::io::BufWriter::new(std::io::stdout().lock()),
                )
                .await
            }
        }
    };
    let (n, settled) = c.rt.block_on(run)?;
    if let Some(f) = &a.cursor_file {
        write_cursor(f, settled.upto)?;
    }
    // On stderr: stdout is the entries alone.
    eprintln!("Exported {n} entries; cursor {}.", settled.upto);
    if settled.open > 0 {
        eprintln!(
            "Stopped there because {} change(s) are still being saved: run again with this \
             cursor for the rest.",
            settled.open
        );
    }
    Ok(())
}

/// Write the settled entries after `after` to `out`, a page at a time, and
/// flush it.
async fn write_entries(
    db: &Db,
    f: &Filter,
    after: i64,
    wait: Duration,
    format: Format,
    site: &str,
    out: &mut impl Write,
) -> Result<(u64, export::Settled)> {
    if !export::knows(db, after).await? {
        bail!(
            "the cursor {after} is past the log's newest entry: is it another site's, or was \
             the database restored from a backup? Start again from an id it has (--after)"
        );
    }
    let settled = export::settle(db, after, wait).await?;
    let mut at = after;
    let mut n = 0;
    loop {
        let page = export::read(db, f, at, settled.upto, export::PAGE).await?;
        let Some(last) = page.last() else { break };
        at = last.id;
        n += page.len() as u64;
        for e in &page {
            writeln!(out, "{}", e.line(format, site))?;
        }
        if (page.len() as i64) < export::PAGE {
            break;
        }
    }
    out.flush()?;
    Ok((n, settled))
}

/// The export's file: the log names people, so a new one is the owner's
/// alone.
fn append_to(p: &Path) -> Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(p)
        .with_context(|| format!("opening {}", p.display()))
}

fn read_cursor(p: &Path) -> Result<i64> {
    match std::fs::read_to_string(p) {
        Ok(t) => t
            .trim()
            .parse()
            .ok()
            .filter(|n| *n >= 0)
            .with_context(|| format!("{} does not hold a cursor (an entry's id)", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

/// Replace the cursor file in one step: a crash leaves the old or the new.
fn write_cursor(p: &Path, cursor: i64) -> Result<()> {
    let mut name = p.as_os_str().to_owned();
    name.push(".new");
    let new = PathBuf::from(name);
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&new)?;
        writeln!(f, "{cursor}")?;
        f.sync_data()?;
        std::fs::rename(&new, p)
    };
    write().with_context(|| format!("writing {}", p.display()))
}

/// The push's state in a sentence.
pub(crate) fn summary(s: &Status) -> String {
    let mut out = match s.waiting {
        0 => "audit export: up to date".to_string(),
        n => format!(
            "audit export: {}{n} entries waiting, the oldest for {} s",
            if n >= export::WAITING_MAX {
                "at least "
            } else {
                ""
            },
            s.lag_s.unwrap_or(0)
        ),
    };
    out.push_str(&match s.sent_s_ago {
        Some(t) => format!("; last delivery {t} s ago (cursor {})", s.cursor),
        None => "; nothing delivered yet".to_string(),
    });
    if let Some(e) = &s.last_error {
        out.push_str(&format!(
            "; FAILING ({} in a row, last {} s ago): {e}",
            s.failures,
            s.last_error_s_ago.unwrap_or(0)
        ));
    }
    if s.gap_entries > 0 {
        out.push_str(&format!(
            "; {} entries were removed before they were sent (last gap: ids {} to {})",
            s.gap_entries,
            s.gap_from.unwrap_or(0),
            s.gap_to.unwrap_or(0)
        ));
    }
    out
}

/// The push's state for the health detail, read at most every
/// [`HEALTH_EVERY`] whoever asks.
#[derive(Clone)]
pub(crate) struct Health(Arc<tokio::sync::Mutex<Option<Reading>>>);

/// When the state was read, and what was read.
type Reading = (Instant, Option<Status>);

const HEALTH_EVERY: Duration = Duration::from_secs(10);

impl Health {
    /// `None` without `[audit.export]`.
    pub(crate) fn new(cfg: &SiteConfig) -> Option<Health> {
        cfg.audit
            .as_ref()
            .is_some_and(|a| a.contains_key("export"))
            .then(|| Health(Arc::default()))
    }

    /// The state; `None` when the database does not say within a second.
    /// Never wakes a sleeping one.
    pub(crate) async fn get(&self, db: &Db) -> Option<Status> {
        let mut last = self.0.lock().await;
        if let Some((at, s)) = &*last
            && at.elapsed() < HEALTH_EVERY
        {
            return s.clone();
        }
        let read = engine_db::sleep::quietly(export::status(db));
        let s = tokio::time::timeout(Duration::from_secs(1), read)
            .await
            .ok()
            .and_then(|r| r.ok());
        *last = Some((Instant::now(), s.clone()));
        s
    }
}

/// The `Audit log export` section of `engine doctor` (empty without
/// `[audit.export]`).
pub(crate) fn doctor_report(site: &Path) -> String {
    let Ok((cfg, _)) = engine_core::builder::load_config(site) else {
        return String::new();
    };
    if Health::new(&cfg).is_none() {
        return String::new();
    }
    let mut out = format!("\nAudit log export ({SECTION})\n");
    let e = match config(&cfg) {
        Ok(AuditConfig {
            export: Some(e), ..
        }) => e,
        Ok(_) => return String::new(),
        Err(e) => {
            out.push_str(&format!("  configuration: {e:#}\n"));
            return out;
        }
    };
    let secret = match (&e.secret_env, &e.secret_credential) {
        (Some(v), _) if std::env::var_os(v).is_some_and(|x| !x.is_empty()) => {
            format!("secret from {v} (set)")
        }
        (Some(v), _) => format!("secret from {v} (NOT SET here: deliveries will fail)"),
        (_, Some(c)) => format!("secret from the credential {c}"),
        _ => String::new(),
    };
    out.push_str(&format!(
        "  POST {} as {}, every {} ({secret}){}\n",
        crate::doctor::redact_url(&e.url),
        e.format.as_str(),
        e.every,
        if cfg!(feature = "jobs") {
            ""
        } else {
            " (NOT IN THIS BUILD: it needs the `jobs` feature)"
        }
    ));
    let state = crate::db::db_config(site).and_then(|c| {
        let c = c.context("no database configured")?;
        crate::runtime()?.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                let db = Db::connect(&c).await?;
                let s = export::status(&db).await;
                db.close().await;
                s
            })
            .await
            .map_err(|_| anyhow::anyhow!("no answer within 5 s"))?
        })
    });
    match state {
        Ok(s) => out.push_str(&format!("  {}\n", summary(&s))),
        Err(x) => out.push_str(&format!("  its state can't be read: {x:#}\n")),
    }
    out
}

#[cfg(feature = "jobs")]
pub(crate) use push::register;

/// The push job.
#[cfg(feature = "jobs")]
mod push {
    use super::*;
    use engine_jobs::{Handlers, Jobs, Schedule, backoff_seconds};
    use engine_lifecycle::export::ExportConfig;
    use engine_webhooks::{Outbound, Signed, post_signed};

    /// The job's kind and its schedule's name.
    pub(super) const KIND: &str = "engine.audit-export";
    /// What the signed request says it carries.
    pub(super) const EVENT: &str = "audit.export";
    /// A request ends with the entry that reaches this many bytes.
    const MAX_BYTES: usize = 1 << 20;
    /// A run hands its worker back after this long; a new job goes on with
    /// the rest, behind the jobs queued meanwhile.
    const RUN: Duration = Duration::from_secs(20);
    /// How long a run waits for changes being saved.
    const SETTLE: Duration = Duration::from_secs(1);
    /// The wait after a first failure, doubled up to the longest.
    const RETRY_FIRST: f64 = 30.0;
    const RETRY_MAX: f64 = 3600.0;

    pub(super) fn check(e: &ExportConfig) -> Result<()> {
        outbound(e)?;
        every(e)?;
        Ok(())
    }

    fn outbound(e: &ExportConfig) -> Result<Outbound> {
        Outbound::new(&e.url, SECTION, Duration::from_secs(e.timeout_seconds))
    }

    fn every(e: &ExportConfig) -> Result<Duration> {
        let d =
            engine_jobs::parse_duration(&e.every).with_context(|| format!("{SECTION} every"))?;
        if !(Duration::from_secs(5)..=Duration::from_secs(86_400)).contains(&d) {
            bail!("{SECTION} every is 5s to 1d");
        }
        Ok(d)
    }

    /// The push's handler and schedule, with `[audit.export]` set.
    pub(crate) fn register(
        handlers: &mut Handlers,
        site: &Path,
        cfg: &SiteConfig,
        db: &Db,
        public_url: &str,
    ) -> Result<Option<Schedule>> {
        let Some(e) = config(cfg)?.export else {
            return Ok(None);
        };
        let schedule = Schedule {
            name: KIND.into(),
            kind: KIND.into(),
            every: every(&e)?,
            payload: serde_json::json!({}),
        };
        let push = Arc::new(Push {
            to: outbound(&e)?,
            cfg: e,
            site: site.to_path_buf(),
            label: site_label(public_url),
            db: db.clone(),
        });
        handlers.register(KIND, move |cx| {
            let push = push.clone();
            async move {
                if push.run(&format!("job {}", cx.id), RUN).await? {
                    Jobs::new(push.db.clone())
                        .enqueue(KIND, serde_json::json!({}))
                        .await?;
                }
                Ok(())
            }
        });
        Ok(Some(schedule))
    }

    pub(super) struct Push {
        pub(super) to: Outbound,
        pub(super) cfg: ExportConfig,
        pub(super) site: PathBuf,
        pub(super) label: String,
        pub(super) db: Db,
    }

    impl Push {
        /// Send what is waiting, in order, one request after the other;
        /// `true` when time ran out first. The cursor moves only after a
        /// 2xx.
        ///
        /// A failed delivery is recorded with its own backoff and is not an
        /// error of the job: the job would pile up in the queue with each
        /// tick, die after its attempts, and its failures would switch off
        /// the compartment it shares with the webhooks.
        pub(super) async fn run(&self, who: &str, time: Duration) -> Result<bool> {
            let started = Instant::now();
            // Longer than one request and what goes around it; renewed by
            // each confirmed one.
            let lease = self.to.timeout + Duration::from_secs(30);
            let Some((mut cursor, failures)) = export::claim(&self.db, who, lease).await? else {
                return Ok(false);
            };
            let settled = export::settle(&self.db, cursor, SETTLE).await?;
            let mut failures = failures;
            let more = loop {
                let (body, first, last) = self.batch(cursor, settled.upto).await?;
                if body.is_empty() {
                    break false;
                }
                if let Err(e) = self.send(body, &format!("{first}-{last}")).await {
                    let e = engine_core::log::scrub(&e).into_owned();
                    failures = failures.saturating_add(1);
                    let retry =
                        backoff_seconds(RETRY_FIRST, RETRY_MAX, failures, spread(first, failures));
                    engine_core::log::error(&format!(
                        "audit export: {e} ({failures} in a row; entries wait from id {first}, \
                         next try in {retry:.0} s)"
                    ));
                    export::failed(&self.db, who, &e, Duration::from_secs_f64(retry)).await?;
                    return Ok(false);
                }
                failures = 0;
                if !export::confirm(&self.db, who, cursor, last, lease).await? {
                    // Another sender took over after this lease ran out.
                    return Ok(false);
                }
                cursor = last;
                if started.elapsed() >= time {
                    break cursor < settled.upto;
                }
            };
            export::release(&self.db, who).await?;
            Ok(more)
        }

        /// The next request's body, and its first and last ids.
        async fn batch(&self, after: i64, upto: i64) -> Result<(String, i64, i64)> {
            let (mut body, mut first, mut last) = (String::new(), 0, after);
            let mut left = self.cfg.batch as i64;
            let all = Filter::default();
            while left > 0 {
                let want = left.min(export::PAGE);
                let page = export::read(&self.db, &all, last, upto, want).await?;
                let full = page.len() as i64 == want;
                left -= page.len() as i64;
                for e in &page {
                    if first == 0 {
                        first = e.id;
                    }
                    body.push_str(&e.line(self.cfg.format, &self.label));
                    body.push('\n');
                    last = e.id;
                    if body.len() >= MAX_BYTES {
                        return Ok((body, first, last));
                    }
                }
                if !full {
                    break;
                }
            }
            Ok((body, first, last))
        }

        async fn send(&self, body: String, delivery: &str) -> Result<(), String> {
            let secret = self.secret().await.map_err(|e| format!("{e:#}"))?;
            post_signed(
                &self.to.client,
                &Signed {
                    url: &self.to.url,
                    section: SECTION,
                    timeout: self.to.timeout,
                    secret: &secret,
                    content_type: self.cfg.format.content_type(),
                    event: EVENT,
                    delivery,
                },
                body,
            )
            .await
            .map(|_| ())
            .map_err(|(_, why)| why)
        }

        /// Read for each request, so a changed credential needs no restart.
        async fn secret(&self) -> Result<String> {
            if let Some(v) = &self.cfg.secret_env {
                return std::env::var(v)
                    .ok()
                    .filter(|s| !s.is_empty())
                    .with_context(|| {
                        format!("the environment variable {v} (secret_env) is not set")
                    });
            }
            let name = self.cfg.secret_credential.as_deref().unwrap_or_default();
            let key = crate::ops::site_key(&self.site)?;
            let all =
                engine_lifecycle::credentials::Credentials::load(&self.db, key.as_ref()).await?;
            all.get(name)
                .map(|s| s.expose().to_string())
                .filter(|s| !s.is_empty())
                .with_context(|| format!("the site has no credential {name} (secret_credential)"))
        }
    }

    /// The backoff's spread (0 to 1), so sites that lost one collector
    /// together don't all come back together.
    fn spread(id: i64, failures: i32) -> f64 {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_i64(id);
        h.write_i32(failures);
        (h.finish() % 1000) as f64 / 1000.0
    }
}

#[cfg(all(test, feature = "jobs"))]
#[path = "audit_export_tests.rs"]
mod tests;
