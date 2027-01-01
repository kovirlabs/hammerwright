//! `engine jobs` and the job handlers `engine serve` runs (feature `jobs`).

use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Subcommand;
use engine_core::builder;
use engine_core::config::SiteConfig;
#[cfg(feature = "publish")]
use engine_db::Db;
use engine_jobs::{Handlers, Jobs, JobsConfig, Schedule};

use crate::SiteArg;

#[derive(Subcommand)]
pub enum JobsCmd {
    /// List jobs, newest first.
    List {
        #[command(flatten)]
        site: SiteArg,
        /// queued, running, done or dead.
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: i64,
    },
    /// Queue a dead job again with fresh attempts.
    Retry {
        #[command(flatten)]
        site: SiteArg,
        id: i64,
    },
    /// Run job workers only (no web server), e.g. as a second process.
    Work {
        #[command(flatten)]
        site: SiteArg,
    },
}

/// The queue, its handlers and (with `mail`) the mailer of a site.
pub struct Parts {
    pub handlers: Handlers,
    pub config: JobsConfig,
    /// The engine's recurring jobs ([`engine_schedules`]) and the site's
    /// scheduled backup (`[backup] every`).
    pub schedules: Vec<Schedule>,
    /// The site's CDN purger (`[cache.cdn] purge`), if it has one, for
    /// the Site maintenance page's purge by tag (a server with `admin` and
    /// `publish`, D039).
    #[cfg(all(feature = "admin", feature = "publish"))]
    pub cdn: Option<engine_cdn::Purge>,
    #[cfg(feature = "mail")]
    pub mailer: engine_mail::Mailer,
    /// The renderer that checks due releases' pages before they publish
    /// (quality checks, spec v1.2): set by a server once it has one. In
    /// `engine jobs work` it stays empty and due releases wait for a
    /// server's worker.
    #[cfg(feature = "workflow")]
    pub preview: engine_admin::preview::Slot,
    /// For what a server fetches at its start.
    #[cfg(feature = "saml")]
    pub federations: engine_auth::Auth,
}

/// The engine's own recurring jobs.
pub fn engine_schedules() -> Vec<Schedule> {
    #[allow(unused_mut)]
    let mut v = vec![Schedule {
        name: "engine.cleanup".into(),
        kind: "engine.cleanup".into(),
        every: Duration::from_secs(3600),
        payload: serde_json::json!({}),
    }];
    // Due-soon and overdue review steps (`workflow`): once across nodes,
    // like every schedule (its row is locked by the node that runs it).
    #[cfg(feature = "workflow")]
    v.push(Schedule {
        name: engine_admin::workflow::DUE_KIND.into(),
        kind: engine_admin::workflow::DUE_KIND.into(),
        every: Duration::from_secs(900),
        payload: serde_json::json!({}),
    });
    // Scheduled releases (`workflow`): every minute, once across nodes;
    // the release's row is claimed by the publishing transaction too.
    #[cfg(feature = "workflow")]
    v.push(Schedule {
        name: engine_admin::releases::DUE_KIND.into(),
        kind: engine_admin::releases::DUE_KIND.into(),
        every: Duration::from_secs(60),
        payload: serde_json::json!({}),
    });
    v
}

/// Handlers of every compiled feature for a site.
#[allow(unused_variables)]
pub fn parts(
    site: &Path,
    cfg: &SiteConfig,
    pools: &engine_db::Pools,
    public_url: &str,
) -> Result<Parts> {
    let db = &pools.site;
    let config = JobsConfig::from_site(cfg.jobs.as_ref())?;
    let jobs = Jobs::new(db.clone());
    let mut handlers = Handlers::new();
    let j = jobs.clone();
    #[cfg(feature = "forms")]
    let forms = engine_forms::FormStore::new(db.clone());
    let audit = crate::life::audit_config(cfg)?;
    let cleanup_db = db.clone();
    // What changes to accounts still owe the site's database
    // (`engine_auth::outbox`): normally nothing, each change relays its own.
    #[cfg(feature = "auth")]
    let outbox = alerts_auth(
        cfg,
        pools,
        public_url,
        #[cfg(feature = "mail")]
        None,
    )?;
    #[cfg(any(feature = "forms", feature = "content"))]
    let cleanup_site = site.to_path_buf();
    handlers.register("engine.cleanup", move |_ctx| {
        let j = j.clone();
        let (audit, db) = (audit.clone(), cleanup_db.clone());
        #[cfg(feature = "forms")]
        let forms = forms.clone();
        #[cfg(feature = "auth")]
        let outbox = outbox.clone();
        #[cfg(any(feature = "forms", feature = "content"))]
        let site = cleanup_site.clone();
        async move {
            // Finished jobs a week, dead ones a month.
            let n = j
                .prune(
                    Duration::from_secs(7 * 86_400),
                    Duration::from_secs(30 * 86_400),
                )
                .await?;
            #[cfg(feature = "forms")]
            forms.prune_events().await?;
            if n > 0 {
                eprintln!("jobs: removed {n} finished job(s)");
            }
            // The audit log's retention (`[audit] retention_days`), and
            // webhook deliveries a month (the delivery log).
            let a = engine_lifecycle::audit::prune(&db, &audit).await?;
            if a.removed > 0 {
                eprintln!(
                    "audit: removed {} entries older than {} days",
                    a.removed, audit.retention_days
                );
            }
            if let Some(w) = a.warning() {
                engine_core::log::error(&w);
            }
            engine_webhooks::prune(&db, 30).await?;
            // The users database may be the only one that is down: its error
            // is this run's, after the retention rules, which need the
            // site's alone.
            #[cfg(feature = "auth")]
            let accounts = async {
                outbox.relay_outbox().await?;
                outbox.privacy_prune().await?;
                #[cfg(feature = "oauth")]
                engine_api::oauth::prune(outbox.db()).await?;
                anyhow::Ok(())
            }
            .await;
            // What the retention rules say, last: the jobs above do not
            // wait for it. Well inside a job's 600 seconds; the next run
            // goes on. Content's failure does not keep the submissions.
            #[cfg(feature = "content")]
            let content = {
                let who = engine_lifecycle::Actor::job("engine.cleanup");
                let within = Duration::from_secs(120);
                let r = crate::retention::run_content(&db, &site, &who, within).await;
                for e in r.iter().flatten() {
                    eprintln!(
                        "content: archived {} and deleted {} item(s) of `{}`, {} refused",
                        e.archived,
                        e.deleted.len(),
                        e.item_type,
                        e.refused
                    );
                }
                r
            };
            #[cfg(feature = "forms")]
            {
                let who = engine_lifecycle::Actor::job("engine.cleanup");
                let within = Duration::from_secs(120);
                let (done, files) = crate::retention::run(&db, &site, &who, within).await?;
                for e in done {
                    eprintln!(
                        "forms: deleted {} submission(s) of `{}` older than {} days",
                        e.removed, e.form, e.days
                    );
                }
                if files > 0 {
                    eprintln!("forms: deleted {files} file(s) of deleted submissions");
                }
            }
            #[cfg(feature = "content")]
            content?;
            #[cfg(feature = "auth")]
            accounts?;
            Ok(())
        }
    });
    let mut schedules = engine_schedules();
    // Outbound webhooks (`[[webhooks]]`): the deliveries the lifecycle
    // queued in each save's transaction.
    if let Some(w) = engine_webhooks::Webhooks::from_config(&cfg.webhooks)? {
        engine_webhooks::register(&mut handlers, w, db.clone());
    }
    // Purges by tag at the CDN after publishing (`[cache.cdn] purge`);
    // the Site maintenance page's purge by tag shares it (D039).
    let cdn = engine_cdn::from_config(&cfg.cache.cdn)?.map(engine_cdn::Purge::new);
    if let Some(p) = &cdn {
        engine_cdn::register(&mut handlers, p.clone());
    }
    // Exports and erasures of a person's data.
    #[cfg(feature = "admin")]
    crate::privacy::register(
        &mut handlers,
        site,
        alerts_auth(
            cfg,
            pools,
            public_url,
            #[cfg(feature = "mail")]
            None,
        )?,
    );
    // Applies payment provider events to orders (`payments` feature).
    #[cfg(feature = "payments")]
    engine_payments::register_jobs(&mut handlers, db.clone());
    #[cfg(feature = "mail")]
    let mailer = {
        let mc = engine_mail::MailConfig::from_site(cfg.mail.as_ref())?;
        let m = engine_mail::Mailer::new(jobs.clone(), mc, site, &cfg.site.name, public_url)?;
        m.register(&mut handlers);
        m
    };
    // A dead job is an operator alert (`engine_auth::alerts`).
    #[cfg(feature = "auth")]
    {
        let auth = alerts_auth(
            cfg,
            pools,
            public_url,
            #[cfg(feature = "mail")]
            Some(&mailer),
        )?;
        handlers.on_dead(move |d: engine_jobs::DeadJob| {
            let auth = auth.clone();
            async move {
                let error: String = d.error.chars().take(300).collect();
                auth.raise_alert(engine_auth::alerts::Raise {
                    kind: engine_auth::alerts::kind::JOB_FAILED,
                    severity: engine_auth::alerts::Severity::Warning,
                    subject: format!("Job {} ({}) failed on its last attempt", d.id, d.kind),
                    detail: serde_json::json!({
                        "job_id": d.id,
                        "job_kind": d.kind,
                        "error": error,
                    }),
                    key: format!("job_failed:{}", d.kind),
                })
                .await;
            }
        });
    }
    #[cfg(feature = "workflow")]
    let store = {
        let reg = engine_content::Registry::load(site)?;
        engine_content::store::Store::new(db.clone(), std::sync::Arc::new(reg))
    };
    // Due-soon and overdue notices of review steps (`workflow`).
    #[cfg(feature = "workflow")]
    {
        let auth = alerts_auth(
            cfg,
            pools,
            public_url,
            // Like the server's: the log while no SMTP server is set up.
            #[cfg(feature = "mail")]
            Some(&mailer).filter(|m| m.configured()),
        )?;
        let notices = store.clone();
        handlers.register(engine_admin::workflow::DUE_KIND, move |_ctx| {
            let (auth, store) = (auth.clone(), notices.clone());
            async move {
                let (soon, late) = engine_admin::workflow::due_notices(&store, &auth).await?;
                if soon + late > 0 {
                    eprintln!("workflow: {soon} review step(s) due soon, {late} overdue: notified");
                }
                Ok(())
            }
        });
    }
    // Scheduled releases (`workflow`): every member in one transaction;
    // then scheduled unpublish of releases and items.
    #[cfg(feature = "workflow")]
    let preview = engine_admin::preview::Slot::default();
    #[cfg(feature = "workflow")]
    {
        // Held releases' owners are told (the log while no SMTP server
        // is set up).
        let auth = alerts_auth(
            cfg,
            pools,
            public_url,
            #[cfg(feature = "mail")]
            Some(&mailer).filter(|m| m.configured()),
        )?;
        let slot = preview.clone();
        handlers.register(engine_admin::releases::DUE_KIND, move |_ctx| {
            let store = store.clone();
            let auth = auth.clone();
            let checker = slot.get().cloned();
            async move {
                engine_admin::releases::run_due(&store, Some(&auth), checker.as_deref()).await?;
                Ok(())
            }
        });
    }
    // Federations' metadata (`saml`): what identity providers there are.
    #[cfg(feature = "saml")]
    let federations = alerts_auth(
        cfg,
        pools,
        public_url,
        #[cfg(feature = "mail")]
        None,
    )?;
    #[cfg(feature = "saml")]
    {
        let auth = federations.clone();
        for f in auth.saml_federations() {
            schedules.push(Schedule {
                name: format!("{}.{}", engine_auth::saml::feeds::JOB, f.name),
                kind: engine_auth::saml::feeds::JOB.into(),
                every: Duration::from_secs(u64::from(f.refresh_minutes) * 60),
                payload: serde_json::json!({ "federations": [f.name] }),
            });
        }
        let site = site.to_path_buf();
        if !auth.saml_federations().is_empty() {
            handlers.register(engine_auth::saml::feeds::JOB, move |ctx| {
                let (auth, site) = (auth.clone(), site.clone());
                async move {
                    let names = ctx.payload["federations"].as_array().cloned();
                    let mut failed = None;
                    for name in names.unwrap_or_default() {
                        let name = name.as_str().unwrap_or_default();
                        if let Err(e) = auth.saml_refresh(name, &site).await {
                            eprintln!("saml: {name}: {e:#}");
                            failed = Some(e);
                        }
                    }
                    failed.map_or(Ok(()), Err)
                }
            });
        }
    }
    // The site crate's (App::job).
    crate::app::register_jobs(
        &mut handlers,
        db,
        #[cfg(feature = "mail")]
        Some(&mailer),
    );
    crate::backup::register(&mut handlers, site, cfg)?;
    // The audit log's push to a collector (`[audit.export]`).
    schedules.extend(crate::audit_export::register(
        &mut handlers,
        site,
        cfg,
        db,
        public_url,
    )?);
    schedules.extend(crate::backup::schedules(site, cfg)?);
    Ok(Parts {
        handlers,
        config,
        schedules,
        #[cfg(all(feature = "admin", feature = "publish"))]
        cdn,
        #[cfg(feature = "mail")]
        mailer,
        #[cfg(feature = "workflow")]
        preview,
        #[cfg(feature = "saml")]
        federations,
    })
}

/// An [`engine_auth::Auth`] for raising alerts and notices outside the
/// server (the job worker, `engine` commands): it emails through `mailer`
/// (queued, like the server's), or logs without mail.
#[cfg(feature = "auth")]
pub(crate) fn alerts_auth(
    cfg: &SiteConfig,
    pools: &engine_db::Pools,
    public_url: &str,
    #[cfg(feature = "mail")] mailer: Option<&engine_mail::Mailer>,
) -> Result<engine_auth::Auth> {
    #[allow(unused_mut)]
    let mut notifier: std::sync::Arc<dyn engine_auth::AccountNotifier> =
        std::sync::Arc::new(engine_auth::LogNotifier);
    #[cfg(feature = "mail")]
    if let Some(m) = mailer {
        notifier = std::sync::Arc::new(engine_mail::MailNotifier { mailer: m.clone() });
    }
    Ok(engine_auth::Auth::new(
        pools.clone(),
        engine_auth::AuthConfig::from_site(cfg.auth.as_ref())?,
        &cfg.site.name,
        public_url,
        notifier,
    ))
}

/// Queue the CDN purge of a publish batch that changed `changed` (or
/// everything) when `[cache.cdn] purge` is set. Never fails the caller: an
/// error is printed (the CDN's copies then expire after `shared_max_age`).
#[cfg(feature = "publish")]
pub async fn queue_purge(
    db: &Db,
    cdn: &engine_core::cdn::CdnConfig,
    changed: &[String],
    everything: bool,
) {
    if !cdn.enabled || cdn.purge == engine_core::cdn::PurgeKind::None {
        return;
    }
    let keys = cdn.purge_keys(changed, everything);
    if let Err(e) = engine_cdn::enqueue(&Jobs::new(db.clone()), cdn, &keys).await {
        eprintln!(
            "cdn: queueing a purge of {} key(s) failed: {e:#}",
            keys.len()
        );
    }
}

pub fn jobs_cmd(cmd: JobsCmd) -> Result<()> {
    match cmd {
        JobsCmd::List {
            site,
            status,
            limit,
        } => {
            if let Some(s) = &status
                && !["queued", "running", "done", "dead"].contains(&s.as_str())
            {
                bail!("--status is queued, running, done or dead");
            }
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            let jobs = Jobs::new(c.db.clone());
            let list = c.rt.block_on(jobs.list(status.as_deref(), limit))?;
            for (s, n) in c.rt.block_on(jobs.counts())? {
                print!("{s}: {n}  ");
            }
            println!();
            for j in list {
                println!(
                    "{:>6}  {:<8} {:<20} attempts {}/{}  run_at {}{}",
                    j.id,
                    j.status,
                    j.kind,
                    j.attempts,
                    j.max_attempts,
                    j.run_at,
                    j.last_error
                        .map(|e| format!("\n        last error: {e}"))
                        .unwrap_or_default()
                );
            }
        }
        JobsCmd::Retry { site, id } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            if !c.rt.block_on(Jobs::new(c.db.clone()).retry(id))? {
                bail!("job {id} is not dead (only dead jobs can be retried)");
            }
            println!("Job {id} queued again.");
        }
        JobsCmd::Work { site } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            let (cfg, _) = builder::load_config(&site.site)?;
            let public_url = std::env::var("ENGINE_PUBLIC_URL")
                .ok()
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| cfg.site.base_url.clone());
            let p = parts(&site.site, &cfg, &c.pools, &public_url)?;
            #[cfg(feature = "mail")]
            if p.mailer.config().dkim_selector.is_some() {
                let key = crate::ops::site_key(&site.site)?;
                let all =
                    c.rt.block_on(engine_lifecycle::credentials::Credentials::load(
                        &c.db,
                        key.as_ref(),
                    ))?;
                crate::mail::set_signing(&p.mailer, &all);
            }
            let mut wo = engine_jobs::WorkerOptions::from_config(&p.config)?;
            wo.schedules.extend(p.schedules.clone());
            // Each kind's compartment: its share of these workers and of
            // the pool, its breaker (DECISIONS.md, "Compartments: the core").
            let reg = crate::compartments::registry(&c.db, &site.site, c.rt.handle(), true);
            reg.set_workers(wo.concurrency);
            for k in p.handlers.kinds() {
                reg.enable(engine_core::compartments::Compartment::for_job(&k));
            }
            wo.compartments = Some(reg);
            crate::backup::warn_without_key(&site.site, &cfg);
            println!(
                "Job workers: {} at a time, kinds: {} (Ctrl+C to stop)",
                wo.concurrency,
                p.handlers.kinds().join(", ")
            );
            c.rt.block_on(engine_jobs::run(
                c.db.clone(),
                p.handlers,
                wo,
                crate::shutdown_signal(),
            ))?;
        }
    }
    Ok(())
}
