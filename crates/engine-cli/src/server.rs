//! `engine serve` for a site with a database: the static server plus, per
//! compiled feature, render-on-miss and the publish listener (`publish`),
//! `request`-mode pages with the fragment cache, `/account/` (`auth`),
//! `/account/oidc/` (`oidc`), `/account/saml/` (`saml`), `/admin/` (`admin`), form posts (`forms`), job
//! workers (`jobs`), email (`mail`) and the shop (`payments`). Template and
//! Markdown edits are picked up while it runs.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use engine_core::builder::{self, BuildOptions, Extensions, Renderer, SiteExtension};
use engine_core::compartments::{self as cm, Compartment, Registry};
use engine_core::serve::{self, ServeConfig};
use notify::{RecursiveMode, Watcher};

/// The renderer currently in use (swapped when templates change).
pub type CurrentRenderer = Arc<dyn Fn() -> Arc<Renderer> + Send + Sync>;

/// Options of `engine serve` (and of `engine dev`, which runs the same
/// server with [`DevServe`]).
pub struct ServeOptions {
    /// Run job workers in this process (`jobs` feature).
    pub workers: bool,
    /// `engine dev`: live reload, rebuilds and the developer tools. Only
    /// `dev::run` sets it; `engine serve` passes `None`.
    pub dev: Option<DevServe>,
}

/// What `engine dev` adds to the server.
pub struct DevServe {
    pub tools: Arc<crate::devtools::DevTools>,
    /// Bumped after each rebuild (the browser reloads).
    pub version: tokio::sync::watch::Sender<u64>,
    /// The build's options (`--drafts`).
    pub build: BuildOptions,
    /// TagCheck after each rebuild.
    pub checker: Option<crate::check::Checker>,
}

/// Whether `site` needs this server (database content, or a database and a
/// feature that uses it) rather than the plain static one. An error when
/// the site crate's handlers need a database the site does not name.
pub fn wanted(site: &Path) -> Result<bool> {
    let (cfg, _) = builder::load_config(site)?;
    #[cfg(feature = "content")]
    let has_content = engine_content::site::uses_content(site, &cfg);
    #[cfg(not(feature = "content"))]
    let has_content = false;
    let _ = &cfg;
    let has_db = crate::db::db_config(site)?.is_some();
    let db_features = cfg!(any(
        feature = "auth",
        feature = "forms",
        feature = "jobs",
        feature = "media",
        feature = "realtime"
    ));
    if !(has_content || (has_db && db_features)) {
        if crate::app::needs_database() {
            bail!(
                "this site's handlers and queries (App::route, App::query) need its database: \
                 set `[database] url` in site.toml or {}",
                engine_db::config::URL_ENV
            );
        }
        return Ok(false);
    }
    Ok(true)
}

/// Serve a site that has database content, accounts, forms or jobs.
/// `Ok(false)` if it has none of them (the plain static server applies).
pub fn serve(site: &Path, addr: SocketAddr, opts: ServeOptions) -> Result<bool> {
    let site = site
        .canonicalize()
        .with_context(|| format!("site folder {}", site.display()))?;
    if !wanted(&site)? {
        return Ok(false);
    }
    let (cfg, _) = builder::load_config(&site)?;
    // Log lines carry the site (its folder name) and, with
    // ENGINE_LOG_FORMAT=json, are one JSON object each.
    engine_core::log::init(
        engine_core::log::Format::from_env(),
        site.file_name().map(|n| n.to_string_lossy().into_owned()),
    );
    let ServeOptions { workers, dev } = opts;
    let command = if dev.is_some() {
        "engine dev"
    } else {
        "engine serve"
    };
    let drafts = dev.as_ref().is_some_and(|d| d.build.drafts);
    let output = builder::output_dir(&site, &cfg, &BuildOptions::default());
    if !output.is_dir() {
        bail!(
            "{} does not exist; run `engine build` first",
            output.display()
        );
    }
    // The hosting admin's choice (environment or /etc/hammerwright/host.toml),
    // never the site's.
    let idle_exit = engine_core::host::engine_idle_exit()?;
    // A sleeping PostgreSQL: also the hosting admin's (off by default).
    let db_sleep = engine_core::host::db_sleep()?;
    let sleep_hooks = db_sleep.as_ref().map(|s| {
        (
            engine_db::sleep::command(s.wake.clone(), s.wake_timeout, "wake"),
            engine_db::sleep::command(s.sleep.clone(), engine_db::sleep::SLEEP_TIMEOUT, "sleep"),
        )
    });
    let sleep_state = site.join(".engine/db-sleep.json");
    // Listen first: published pages are answered from here on, while the
    // database is reached (it may be asleep or down), its migrations are
    // checked and the features are wired. Nothing that needs the database
    // is answered before that is done (DECISIONS.md, "Start on demand").
    engine_core::storage::serve_site(&site);
    let rt = crate::runtime()?;
    #[cfg(feature = "auth")]
    let auth_cfg = engine_auth::AuthConfig::from_site(cfg.auth.as_ref())?;
    #[cfg(feature = "auth")]
    let (cookie_secure, behind_proxy) = (auth_cfg.cookie_secure, auth_cfg.behind_proxy);
    #[cfg(all(feature = "forms", not(feature = "auth")))]
    let (cookie_secure, behind_proxy) = (true, false);
    #[cfg(any(feature = "auth", feature = "forms"))]
    #[allow(unused_variables)]
    let anon = engine_core::web::AnonCsrf {
        secure: cookie_secure,
    };
    // Posts wait on disk while the database is unavailable, and are
    // written to it when it is back; from the first moment, before the
    // database is reached, for the forms defined in the site's files
    // (DECISIONS.md, "Spool form posts during start").
    #[cfg(feature = "forms")]
    let spool = {
        let dir = std::env::var_os(engine_forms::spool::SPOOL_DIR_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| site.join(".engine/spool/forms"));
        let spool = engine_forms::spool::Spool::open(
            &dir,
            engine_core::limits::current().form_spool_bytes,
        )?;
        if !spool.is_empty() {
            println!(
                "Form spool: {} post(s) waiting in {} (written to the database once it answers)",
                spool.len(),
                dir.display()
            );
        }
        Arc::new(spool)
    };
    #[cfg(feature = "forms")]
    let offline_forms = engine_forms::Forms::offline(&site, spool.clone(), rt.handle().clone())?;
    #[cfg(feature = "forms")]
    let early_app = offline_forms.as_ref().map(|f| {
        engine_forms::web::router(f.clone(), Arc::new(crate::formhooks::OfflineHooks), anon)
            .fallback(|| async { serve::unavailable(serve::UNAVAILABLE_PAGE) })
    });
    #[cfg(not(feature = "forms"))]
    let early_app = None;
    let starting = rt.block_on(serve::Starting::early(
        &output,
        addr,
        crate::shutdown_signal(),
        early_app,
        cfg.cache.cdn.enabled,
    ))?;
    let asleep = match (&db_sleep, &sleep_hooks) {
        (Some(s), Some((wake, _))) => Some(crate::db::AsleepStart {
            wake,
            wake_timeout: s.wake_timeout,
            state_file: &sleep_state,
            idle_exit,
        }),
        _ => None,
    };
    let Some(pools) = crate::db::connect_when_reachable(&site, &rt, &starting, asleep)? else {
        rt.block_on(starting.abandon());
        return Ok(true);
    };
    let conn = crate::db::Conn {
        rt,
        db: pools.site.clone(),
        pools,
        site: site.clone(),
    };
    #[allow(unused_variables)]
    let public_url = std::env::var("ENGINE_PUBLIC_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| {
            if cfg.site.base_url.is_empty() {
                format!("http://{addr}")
            } else {
                cfg.site.base_url.clone()
            }
        });
    #[cfg(feature = "realtime")]
    let live_keeps_awake = engine_core::host::live_keeps_awake()?;
    // The closed world and the fake-crawler check (DECISIONS.md,
    // "Closed-world routing"). `engine serve` writes the reflex list the
    // front door reads; `engine dev` keeps its bans in memory.
    cfg.defense.validate().map_err(anyhow::Error::msg)?;
    let reflex_dir = dev.is_none().then(|| site.join(".engine/reflex"));
    if let Some(dir) = &reflex_dir {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("creating the reflex folder {}", dir.display()))?;
    }
    let defense = engine_core::defense::Defense::new(&cfg.defense, &output, reflex_dir);
    defense.reflex.clear();
    let config = ServeConfig {
        root: output.clone(),
        idle_exit,
        defense: Some(defense.clone()),
        // `engine dev` only: live reload and the developer tools' layer.
        live_reload: dev.as_ref().map(|d| d.version.subscribe()),
        outer: dev.as_ref().map(|d| d.tools.layer()),
        ..Default::default()
    };
    let w = wire(Wire {
        site: &site,
        cfg: &cfg,
        pools: conn.pools.clone(),
        rt: conn.rt.handle(),
        output: output.clone(),
        public_url: public_url.clone(),
        addr: addr.to_string(),
        quiet: false,
        drafts,
        workers,
        dev: dev.as_ref(),
        config,
        #[cfg(feature = "mail")]
        capture: None,
        #[cfg(any(feature = "auth", feature = "forms"))]
        anon,
        #[cfg(any(feature = "auth", feature = "forms"))]
        behind_proxy,
        #[cfg(feature = "auth")]
        auth_cfg,
        #[cfg(feature = "forms")]
        spool: spool.clone(),
        #[cfg(feature = "forms")]
        offline_forms: offline_forms.as_ref(),
    })?;
    #[allow(unused_mut)]
    let mut config = w.config;
    let (own, ext, current, app_cx) = (w.own, w.ext, w.current, w.app_cx);
    let reg = w.compartments;
    // Who the client is behind the front door: the control room's rule,
    // or this machine as the proxy when `[auth] behind_proxy` is on.
    #[cfg(feature = "admin")]
    if let Some(c) = &w.control {
        defense.set_trust(c.gate().trust().clone());
    }
    #[cfg(feature = "auth")]
    if behind_proxy {
        defense.set_trust(engine_core::control::Trust {
            proxies: ["127.0.0.0/8", "::1"]
                .iter()
                .filter_map(|n| engine_core::control::Net::parse(n).ok())
                .collect(),
            ..Default::default()
        });
    }
    // Bans end on time, and none outlives this process.
    {
        let d = defense.clone();
        conn.rt.spawn(async move {
            let mut every = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                every.tick().await;
                d.reflex.sweep();
            }
        });
        let d = defense.clone();
        let before = config.on_shutdown.take();
        config.on_shutdown = Some(Arc::new(move || {
            if let Some(f) = &before {
                f();
            }
            d.reflex.clear();
        }));
    }
    crate::compartments::record_state(&reg, &site);
    #[cfg(feature = "admin")]
    if let Some(c) = &w.control {
        c.spawn()?;
    }
    #[cfg(feature = "publish")]
    let publisher = w.publisher;
    #[cfg(feature = "search")]
    let search = w.search;
    #[cfg(feature = "jobs")]
    let jobs_parts = w.jobs_parts;
    #[cfg(feature = "realtime")]
    let live = w.live;
    #[cfg(feature = "forms")]
    let form_spool = w.form_spool;
    // Each stream is an open file: take the hard limit, as servers do.
    #[cfg(feature = "realtime")]
    if let Some(n) = engine_core::resources::raise_open_files() {
        let want = live.stats().limit as u64 + 256;
        if n < want {
            eprintln!(
                "note: the open-file limit ({n}) is below the live-region subscriber limit plus \
                 room for requests ({want}): raise it (LimitNOFILE=) or set [limits] \
                 live_subscribers"
            );
        }
    }

    // Pick up template and Markdown edits.
    #[cfg(feature = "publish")]
    let reload_publisher = publisher.clone();
    let reload_own = own.clone();
    let reload_ext = ext.clone();
    let reload_site = site.clone();
    // `engine dev`: after a reload, the browser reloads (and TagCheck runs).
    let after = dev.as_ref().map(|d| {
        (
            d.version.clone(),
            d.build.clone(),
            d.checker.clone(),
            output.clone(),
        )
    });
    let _watcher = watch_sources(&site, &output, command, move || {
        let fresh = match Renderer::load(&reload_site, drafts, reload_ext.clone()) {
            Ok(r) => r,
            Err(e) => {
                eprintln!(
                    "templates changed, but the site does not load: {e:#} (still serving the previous version)"
                );
                return;
            }
        };
        for w in fresh.warnings() {
            eprintln!("warning: {w}");
        }
        let done = |ok: bool| {
            if let (true, Some((version, _, checker, out))) = (ok, &after) {
                version.send_modify(|v| *v += 1);
                if let Some(c) = checker {
                    match crate::check::dev_summary(c, out) {
                        Ok(s) => println!("{s}"),
                        Err(e) => eprintln!("TagCheck failed: {e:#}"),
                    }
                }
            }
        };
        #[cfg(feature = "publish")]
        if let Some(p) = &reload_publisher {
            match p.reload(fresh) {
                Ok(r) => {
                    println!("{}", r.summary());
                    done(true);
                }
                Err(e) => eprintln!("re-rendering after a template change failed: {e:#}"),
            }
            return;
        }
        if let Some(own) = &reload_own {
            *own.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(fresh);
        }
        println!("Templates reloaded.");
        // `engine dev` without a publisher: the build's pages are written
        // again too (`engine serve` leaves them to `engine build`).
        if let Some((_, opts, ..)) = &after {
            match builder::build_site_with(&reload_site, opts, reload_ext.clone()) {
                Ok(r) => {
                    crate::print_report(&r, false);
                    done(true);
                }
                Err(e) => eprintln!("build failed: {e:#}"),
            }
        }
    })?;

    // Not idle while a job runs, or while the form spool holds posts that
    // could be written now (the database is up); posts waiting for a down
    // database do not keep it awake: the next start replays them.
    {
        #[cfg(feature = "forms")]
        let health = conn.db.health().clone();
        #[cfg(feature = "forms")]
        let form_spool = form_spool.clone();
        #[cfg(feature = "realtime")]
        let live = live_keeps_awake.then(|| live.clone());
        config.busy = Some(Arc::new(move || {
            #[cfg(feature = "jobs")]
            if engine_jobs::running() > 0 {
                return true;
            }
            #[cfg(feature = "realtime")]
            if live.as_ref().is_some_and(|l| l.subscribers() > 0) {
                return true;
            }
            #[cfg(feature = "forms")]
            if form_spool.as_ref().is_some_and(|s| !s.is_empty()) && !health.is_down() {
                return true;
            }
            false
        }));
    }
    // The sleeping database's watchdog (the hosting admin's setting).
    #[allow(unused_mut)]
    let mut sleeper: Option<Arc<engine_db::sleep::Sleeper>> = None;
    if let (Some(s), Some((wake, sleep))) = (&db_sleep, sleep_hooks) {
        #[cfg(feature = "forms")]
        let spool = form_spool.clone();
        #[cfg(feature = "realtime")]
        let live = live_keeps_awake.then(|| live.clone());
        #[cfg(feature = "jobs")]
        let jobs_db = conn.db.clone();
        // Only jobs this process's workers run keep it awake or wake it.
        #[cfg(feature = "jobs")]
        let kinds: Arc<Vec<String>> = Arc::new(
            jobs_parts
                .as_ref()
                .filter(|_| workers)
                .map(|p| p.handlers.kinds())
                .unwrap_or_default(),
        );
        let next_due: engine_db::sleep::NextDue =
            Arc::new(move || -> engine_db::sleep::DueFuture {
                #[cfg(feature = "jobs")]
                {
                    let (db, kinds) = (jobs_db.clone(), kinds.clone());
                    Box::pin(async move { engine_jobs::next_due(&db, &kinds).await })
                }
                #[cfg(not(feature = "jobs"))]
                Box::pin(async { Ok(None) })
            });
        let sl = engine_db::sleep::Sleeper {
            idle: s.idle,
            wake,
            sleep,
            wake_timeout: s.wake_timeout,
            busy: Arc::new(move || {
                #[cfg(feature = "jobs")]
                if engine_jobs::running() > 0 {
                    return true;
                }
                #[cfg(feature = "forms")]
                if spool.as_ref().is_some_and(|s| !s.is_empty()) {
                    return true;
                }
                #[cfg(feature = "realtime")]
                if live.as_ref().is_some_and(|l| l.subscribers() > 0) {
                    return true;
                }
                false
            }),
            next_due,
            state_file: sleep_state.clone(),
        };
        engine_db::sleep::enable(&conn.pools, &sl);
        println!(
            "Database sleep: after {} s unused (the hosting admin's setting)",
            s.idle.as_secs()
        );
        sleeper = Some(Arc::new(sl));
    }
    println!(
        "Serving {} at http://{}/ (Ctrl+C to stop)",
        output.display(),
        starting.local_addr().unwrap_or(addr)
    );
    let run_workers = workers;
    #[cfg(not(feature = "jobs"))]
    let _ = run_workers;
    let db = conn.db.clone();
    let evict_current = current.clone();
    #[cfg(feature = "publish")]
    let hooks_cx = app_cx.clone();
    let _ = &app_cx;
    #[cfg(feature = "realtime")]
    if live_keeps_awake {
        println!("Live regions: open streams keep the site awake (the hosting admin's setting)");
    }
    #[cfg(feature = "auth")]
    let storage_alerts = w.alerts;
    #[cfg(feature = "auth")]
    let accounts = storage_alerts.clone();
    conn.rt.block_on(async move {
        let (stop_tx, _) = tokio::sync::broadcast::channel::<()>(1);
        // Shedding under overload, and compartments that could not start
        // tried again.
        let _monitor = reg.spawn_monitor();
        let _supervisor = reg.spawn_supervisor();
        // The host's supervisor holding this site back (D011): visitors
        // queue, background jobs wait.
        let _host = reg.spawn_host_watch(engine_core::supervisor::site_share_path());
        tokio::spawn(crate::storage::watch(
            site.clone(),
            #[cfg(feature = "auth")]
            storage_alerts,
        ));
        // A new database (or one restored without its index) gets its
        // search index built once; later the change feed keeps it current.
        // Checked beside serving, not before it (a cold start answers
        // sooner; an index that is already built costs one lookup).
        #[cfg(feature = "search")]
        if let Some(s) = &search {
            // On PostgreSQL the index is an unlogged table, which a crash or
            // failover of the database server empties while this server
            // keeps running: look once a minute (one indexed lookup) and
            // refill it.
            let s = s.clone();
            let db_health = db.health().clone();
            tokio::spawn(async move {
                match s.ensure_built().await {
                    Ok(Some(n)) => println!("Search index: {n} document(s)."),
                    Ok(None) => {}
                    Err(e) => eprintln!("search: building the index failed: {e:#}"),
                }
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
                tick.tick().await;
                loop {
                    tick.tick().await;
                    if db_health.is_down() {
                        continue;
                    }
                    match engine_db::sleep::quietly(s.ensure_built()).await {
                        Ok(Some(n)) => {
                            println!("Search index was empty; rebuilt: {n} document(s).")
                        }
                        Ok(None) => {}
                        Err(e) => eprintln!("search: checking the index: {e:#}"),
                    }
                }
            });
        }
        // The publish leader lock (DECISIONS.md, "Several engine nodes on
        // one database"): of the engine processes sharing this database,
        // the one holding it publishes and runs the maintenance jobs.
        #[cfg(feature = "publish")]
        let leader = publisher.as_ref().map(|p| {
            let mut stop = stop_tx.subscribe();
            // Given up when draining begins (SIGTERM), not when the server
            // stops: another node publishes while this one finishes its
            // requests. A batch already running here ends; its writes are
            // atomic renders of the same state the next leader catches up
            // from (DECISIONS.md, "Published output in generations").
            let l =
                engine_db::leader::Leader::spawn(&db, engine_db::leader::PUBLISH_KEY, async move {
                    tokio::select! {
                        _ = stop.recv() => {}
                        _ = engine_core::host::wait_drain() => {}
                    }
                });
            p.set_leader(l.clone());
            l
        });
        // Read by the job workers only when `jobs` and `admin` are on too.
        #[cfg(feature = "publish")]
        let _ = &leader;
        #[cfg(feature = "publish")]
        let listener = if let Some(p) = publisher {
            // The site crate's publish hooks (App::on_publish).
            let _ = crate::app::spawn_publish_hooks(&p, &hooks_cx);
            // Runs until the publisher's reports end (the process does).
            drop(spawn_reports(
                &p,
                reg.clone(),
                evict_current.clone(),
                #[cfg(feature = "search")]
                search.clone(),
                #[cfg(feature = "realtime")]
                live.clone(),
                db.clone(),
            ));
            let mut stop = stop_tx.subscribe();
            Some(tokio::spawn(engine_publish::listener::listen(
                db.clone(),
                p,
                async move {
                    let _ = stop.recv().await;
                },
            )))
        } else {
            None
        };
        let _ = &evict_current;
        #[cfg(feature = "jobs")]
        let workers = if let (true, Some(parts)) = (run_workers, jobs_parts) {
            let crate::jobs::Parts {
                handlers,
                config: jobs_cfg,
                schedules,
                #[cfg(feature = "saml")]
                federations,
                ..
            } = parts;
            let mut stop = stop_tx.subscribe();
            let wo = engine_jobs::WorkerOptions::from_config(&jobs_cfg)?;
            let mut wo = wo;
            wo.schedules.extend(schedules);
            wo.compartments = Some(reg.clone());
            crate::backup::warn_without_key(&site, &cfg);
            #[cfg(all(feature = "admin", feature = "publish"))]
            {
                wo.leader = leader.clone();
                wo.leader_kinds = engine_admin::maintenance::ACTIONS
                    .iter()
                    .map(|a| a.kind.to_string())
                    .chain([crate::backup::KIND.to_string()])
                    .collect();
            }
            // A federation that is new here, or whose settings changed,
            // doesn't wait for its schedule.
            #[cfg(feature = "saml")]
            {
                let names = federations.saml_unfetched().await?;
                if !names.is_empty() {
                    let kind = engine_auth::saml::feeds::JOB;
                    let jobs = engine_jobs::Jobs::new(db.clone());
                    let new = serde_json::json!({});
                    jobs.enqueue_merged(kind, "federations", &names, new, Default::default())
                        .await?;
                }
            }
            println!(
                "Job workers: {} ({} kinds)",
                wo.concurrency,
                handlers.kinds().len()
            );
            Some(tokio::spawn(engine_jobs::run(
                db.clone(),
                handlers,
                wo,
                async move {
                    let _ = stop.recv().await;
                },
            )))
        } else {
            None
        };
        let _ = &db;
        // The one listening connection for the other processes' events
        // (open only while someone here subscribes).
        #[cfg(feature = "realtime")]
        {
            let mut stop = stop_tx.subscribe();
            tokio::spawn(engine_realtime::listen(
                db.clone(),
                live.clone(),
                async move {
                    let _ = stop.recv().await;
                },
            ));
        }
        if let Some(sl) = &sleeper {
            let mut stop = stop_tx.subscribe();
            tokio::spawn(engine_db::sleep::watch(
                conn.pools.clone(),
                sl.clone(),
                async move {
                    let _ = stop.recv().await;
                },
            ));
        }
        let served = starting.serve(config).await;
        // Account mail of the last requests is queued after their answers.
        #[cfg(feature = "auth")]
        if tokio::time::timeout(Duration::from_secs(10), accounts.settle())
            .await
            .is_err()
        {
            eprintln!("auth: stopped before all account mail was queued");
        }
        let _ = stop_tx.send(());
        #[cfg(feature = "jobs")]
        if let Some(w) = workers {
            match w.await {
                Ok(Err(e)) => eprintln!("job workers stopped: {e:#}"),
                Err(e) => eprintln!("job workers stopped: {e}"),
                Ok(Ok(())) => {}
            }
        }
        #[cfg(feature = "publish")]
        if let Some(listener) = listener {
            match listener.await {
                Ok(Err(e)) => eprintln!("publish listener stopped: {e:#}"),
                Err(e) => eprintln!("publish listener stopped: {e}"),
                Ok(Ok(())) => {}
            }
        }
        // An idle exit with sleeping on: the engine is the database's only
        // user, so it sleeps now too (checked as usual first).
        if let Some(sl) = &sleeper
            && engine_core::host::idle_exited()
        {
            match engine_db::sleep::sleep_now(&conn.pools, sl).await {
                Ok(true) | Ok(false) => {}
                Err(e) => eprintln!("database: {e:#}"),
            }
        }
        served
    })?;
    Ok(true)
}

/// What [`wire`] builds a site's server from: `serve` passes what it read
/// and connected before listening, the test client (`testing`) the same
/// for a fresh database.
pub(crate) struct Wire<'a> {
    /// Canonical.
    pub site: &'a Path,
    pub cfg: &'a engine_core::config::SiteConfig,
    pub pools: engine_db::Pools,
    pub rt: &'a tokio::runtime::Handle,
    pub output: PathBuf,
    pub public_url: String,
    /// Where it listens, for the messages printed.
    pub addr: String,
    /// Print nothing about what was wired (the test client).
    pub quiet: bool,
    pub drafts: bool,
    pub workers: bool,
    pub dev: Option<&'a DevServe>,
    /// The server's settings so far (root, idle exit, `engine dev`'s
    /// layer); the routes are added.
    pub config: ServeConfig,
    /// Keep outgoing mail here instead of sending it (the test client).
    #[cfg(feature = "mail")]
    pub capture: Option<engine_mail::Capture>,
    #[cfg(any(feature = "auth", feature = "forms"))]
    pub anon: engine_core::web::AnonCsrf,
    #[cfg(any(feature = "auth", feature = "forms"))]
    pub behind_proxy: bool,
    #[cfg(feature = "auth")]
    pub auth_cfg: engine_auth::AuthConfig,
    #[cfg(feature = "forms")]
    pub spool: Arc<engine_forms::spool::Spool>,
    /// The forms that took posts while the engine started.
    #[cfg(feature = "forms")]
    pub offline_forms: Option<&'a engine_forms::Forms>,
}

/// A site's server, wired: the router's parts and what the background
/// tasks need.
pub(crate) struct Wired {
    pub config: ServeConfig,
    /// Its compartments: `serve` runs their monitor and supervisor.
    pub compartments: Arc<Registry>,
    /// For the operator alerts of `serve`'s own tasks.
    #[cfg(feature = "auth")]
    pub alerts: engine_auth::Auth,
    /// The control room (with the admin): `serve` starts its thread.
    #[cfg(feature = "admin")]
    pub control: Option<Arc<crate::control::ControlRoom>>,
    /// Tasks it started (the form spool's replay), for the test client to
    /// stop; `serve` lets them run until the process ends.
    #[allow(dead_code)]
    pub background: Vec<tokio::task::JoinHandle<()>>,
    /// The server's own renderer, when no publisher brings one.
    pub own: Option<Arc<RwLock<Arc<Renderer>>>>,
    pub ext: Option<Arc<dyn SiteExtension>>,
    pub current: CurrentRenderer,
    pub app_cx: crate::app::Context,
    #[cfg(feature = "publish")]
    pub publisher: Option<Arc<engine_publish::Publisher>>,
    #[cfg(feature = "search")]
    pub search: Option<engine_search::SearchIndex>,
    #[cfg(feature = "jobs")]
    pub jobs_parts: Option<crate::jobs::Parts>,
    #[cfg(feature = "realtime")]
    pub live: engine_realtime::Hub,
    /// The form spool, when the site has forms.
    #[cfg(feature = "forms")]
    pub form_spool: Option<Arc<engine_forms::spool::Spool>>,
}

/// Probe each database, at most once per [`HEALTH_PROBE_EVERY`] whoever
/// asks.
async fn check_databases(pools: &engine_db::Pools) {
    for db in pools.each() {
        db.health().check_recent(HEALTH_PROBE_EVERY).await;
    }
}

/// Whether every database is up, or asleep (which wakes on demand).
fn databases_reachable(pools: &engine_db::Pools) -> bool {
    pools.each().all(|db| {
        let st = db.health().status();
        st.up || st.asleep
    })
}

/// One database in the health detail.
fn database_health(db: &engine_db::Db) -> serde_json::Value {
    let st = db.health().status();
    // What connecting last found, for a failover drill: readiness stays
    // 200 on the published copy while the primary is gone.
    let primary = db.primary();
    serde_json::json!({
        "up": st.up,
        "primary_reachable": primary.reachable,
        "primary_losses": primary.losses,
        "down_for_s": st.down_for.map(|d| d.as_secs_f64()),
        "outages": st.outages,
        "probes": st.probes,
        "last_error": st.last_error,
    })
}

/// Reload the feature flags every [`engine_lifecycle::flags::REFRESH`]
/// (a change made by another process); not while the database sleeps or
/// is down.
async fn refresh_flags(flags: engine_lifecycle::flags::Flags, db: engine_db::Db) {
    let mut tick = tokio::time::interval(engine_lifecycle::flags::REFRESH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tick.tick().await;
        if db.health().is_asleep() || db.health().is_down() {
            continue;
        }
        if let Err(e) = flags.reload(&db).await {
            engine_core::log::warn(&format!("feature flags: reloading: {e:#}"));
        }
    }
}

/// Every compiled feature's routes, render hooks and parts for a site whose
/// database is reachable and migrated: what `serve` answers with once it
/// started, and what the test client drives in-process. Blocks on `rt` for
/// its queries (call it off the runtime's own threads).
pub(crate) fn wire(w: Wire<'_>) -> Result<Wired> {
    let site: PathBuf = w.site.to_path_buf();
    let cfg = w.cfg;
    let pools = w.pools.clone();
    let db = pools.site.clone();
    let rt = w.rt;
    #[allow(unused_variables)]
    let output = w.output.clone();
    #[allow(unused_variables)]
    let public_url = w.public_url.clone();
    #[allow(unused_variables)]
    let addr = w.addr.clone();
    let drafts = w.drafts;
    #[allow(unused_variables)]
    let workers = w.workers;
    let dev = w.dev;
    // The test client wires a server per test: no start-up messages.
    let quiet = w.quiet;
    macro_rules! say {
        ($($t:tt)*) => {
            if !quiet {
                println!($($t)*)
            }
        };
    }
    #[cfg(any(feature = "auth", feature = "forms"))]
    #[allow(unused_variables)]
    let (anon, behind_proxy) = (w.anon, w.behind_proxy);
    #[cfg(feature = "forms")]
    let (spool, offline_forms) = (w.spool.clone(), w.offline_forms);
    #[cfg(feature = "content")]
    let has_content = engine_content::site::uses_content(&site, cfg);
    #[allow(unused_mut)]
    let mut background: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    #[allow(unused_variables)]
    let extras = crate::wiring::extras(&site, cfg, Some(&db), rt)?;
    // The compartments (DECISIONS.md, "Compartments: the core"): every
    // feature below is wired inside one, and a feature whose own
    // migrations are not applied starts off (the others start).
    let reg = crate::compartments::registry(&db, &site, rt, quiet);
    {
        let all = crate::db::migrations_for(&site)?;
        let pending = rt.block_on(pools.pending(&all))?;
        let (_, by) = crate::compartments::split_pending(&pending);
        for (c, ids) in by {
            reg.start_failed(c, crate::compartments::pending_reason(&ids));
            reg.set_starter(c, crate::compartments::migration_starter(&pools, &site, c));
        }
    }

    // Content: the template extension, the store, the publisher.
    #[allow(unused_mut)]
    let mut ext: Option<Arc<dyn SiteExtension>> = Extensions(extras.list.clone()).into_option();
    #[cfg(feature = "admin")]
    let mut admin_parts = None;
    #[cfg(feature = "admin")]
    let mut control: Option<Arc<crate::control::ControlRoom>> = None;
    #[cfg(feature = "api")]
    let mut api_parts: Option<(engine_content::Store, engine_content::ContentSite)> = None;
    #[cfg(feature = "publish")]
    let mut publisher: Option<Arc<engine_publish::Publisher>> = None;
    #[cfg(feature = "search")]
    let mut search: Option<engine_search::SearchIndex> = None;
    // The content types, whose tags anyone may follow live.
    #[cfg(all(feature = "content", feature = "realtime"))]
    let mut live_content: Option<engine_content::ContentSite> = None;
    #[cfg(feature = "content")]
    if has_content {
        // The edge features' own migrations are checked by their
        // compartments (above): one pending leaves that feature off.
        let migrations: Vec<_> = crate::db::migrations_for(&site)?
            .into_iter()
            .filter(|m| crate::compartments::migration_owner(&m.id).is_none())
            .collect();
        let mut app = rt.block_on(engine_content::ContentApp::open(
            &site,
            db.clone(),
            rt.clone(),
            &migrations,
        ))?;
        app.extra = extras.list.clone();
        app.extra
            .extend(crate::wiring::content_extras(cfg, &db, rt, &app.content)?);
        #[cfg(feature = "search")]
        {
            search = Some(crate::wiring::search_index(cfg, &db, &app.content)?);
            reg.enable(Compartment::Search);
        }
        ext = Some(app.extension());
        #[cfg(feature = "realtime")]
        {
            live_content = Some(app.content.clone());
        }
        #[cfg(feature = "admin")]
        {
            admin_parts = Some((app.store.clone(), app.content.clone()));
        }
        #[cfg(feature = "api")]
        {
            api_parts = Some((app.store.clone(), app.content.clone()));
        }
        #[cfg(feature = "publish")]
        {
            let cms = engine_publish::CmsSite::from_app(app);
            let p = Arc::new(crate::cms::publisher(&cms, &site, cfg, rt)?);
            // Assets under the names this renderer links (static/ may have
            // changed since the last build).
            p.write_assets()
                .context("writing the site's assets to the output folder")?;
            publisher = Some(p);
        }
    }

    // The publisher's renderer when there is one; a second one of the
    // server's own would only hold memory.
    #[allow(unused_mut)]
    let mut published: Option<CurrentRenderer> = None;
    #[cfg(feature = "publish")]
    if let Some(p) = publisher.clone() {
        published = Some(Arc::new(move || p.renderer()));
    }
    #[allow(unused_variables)]
    let (own, current): (_, CurrentRenderer) = match published {
        Some(current) => (None, current),
        None => {
            let own = Renderer::load(&site, drafts, ext.clone())?;
            let own = Arc::new(RwLock::new(Arc::new(own)));
            let read = own.clone();
            let current = move || read.read().unwrap_or_else(|p| p.into_inner()).clone();
            (Some(own), Arc::new(current))
        }
    };

    #[allow(unused_mut)]
    let mut config = w.config;
    // Published pages carry their markers' surrogate keys (`[cache.cdn]`).
    config.cdn_markers = cfg.cache.cdn.enabled;
    #[cfg(feature = "forms")]
    #[allow(unused_mut)]
    let mut idle_spool: Option<Arc<engine_forms::spool::Spool>> = None;
    #[allow(unused_mut, unused_assignments)]
    let mut app_router: Option<axum::Router> = None;

    #[cfg(feature = "publish")]
    if let Some(p) = &publisher {
        reg.enable(Compartment::Publish);
        // Feeds, the sitemap, social cards and the redirect file: their
        // own compartment, so one failing never stops a publish.
        reg.enable(Compartment::Sharing);
        p.set_compartments(reg.clone());
        if let Err(e) = p.write_redirects() {
            eprintln!("redirects: writing the redirect file: {e:#}");
        }
    }
    #[cfg(feature = "publish")]
    if let Some(p) = publisher.as_ref().filter(|p| p.renders_on_miss()) {
        let (p, reg) = (p.clone(), reg.clone());
        // In the publisher's compartment: refused while it is degraded
        // ("temporarily unavailable", not a 404), its failures counted.
        config.on_miss = Some(Arc::new(move |path: String| {
            let (p, reg) = (p.clone(), reg.clone());
            Box::pin(async move {
                const C: Compartment = Compartment::Publish;
                let ticket = reg.admit(C).map_err(|r| cm::refused_response(&r, false))?;
                let shown = path.clone();
                let deadline = reg.deadline(C);
                #[cfg(all(feature = "fault-injection", debug_assertions))]
                let fault = reg.fault(C);
                let ran = tokio::time::timeout(
                    deadline,
                    cm::within(C, reg.clone(), async move {
                        tokio::task::spawn_blocking(engine_core::dev::carry(move || {
                            #[cfg(all(feature = "fault-injection", debug_assertions))]
                            match fault {
                                Some(cm::Fault::Panic) => panic!("injected panic in publish"),
                                Some(cm::Fault::Timeout) => std::thread::sleep(deadline * 2),
                                _ => {}
                            }
                            p.render_missing(&path)
                        }))
                        .await
                    }),
                )
                .await;
                let unavailable = || cm::unavailable_response(C, Duration::from_secs(5), false);
                let Ok(ran) = ran else {
                    engine_core::log::error(&format!(
                        "render on miss {shown}: timed out after {:.1} s",
                        deadline.as_secs_f64()
                    ));
                    ticket.finish(cm::Outcome::Failure(format!(
                        "rendering {shown} on a miss timed out after {:.1} s",
                        deadline.as_secs_f64()
                    )));
                    return Err(unavailable());
                };
                #[cfg(all(feature = "fault-injection", debug_assertions))]
                let ran = match (fault, ran) {
                    // A page that made no query: the fault reaches it at
                    // its boundary, as the error it would have hit.
                    (Some(cm::Fault::DbError | cm::Fault::ExhaustPool), Ok(Ok(true))) => {
                        Ok(Err(anyhow::anyhow!("an injected database fault")))
                    }
                    (_, r) => r,
                };
                match ran {
                    Ok(Ok(found)) => {
                        ticket.finish(cm::Outcome::Success);
                        Ok(found)
                    }
                    Ok(Err(e)) if engine_db::health::is_unavailable_any(&e) => {
                        engine_core::log::warn(&format!("render on miss {shown}: {e:#}"));
                        ticket.finish(cm::Outcome::Neutral);
                        Ok(false)
                    }
                    Ok(Err(e)) => {
                        engine_core::log::error(&format!("render on miss {shown}: {e:#}"));
                        ticket.finish(cm::Outcome::Failure(format!("{e:#}")));
                        Err(unavailable())
                    }
                    Err(e) => {
                        engine_core::log::error(&format!("render on miss {shown}: {e}"));
                        ticket.finish(cm::Outcome::Failure(format!("{e}")));
                        Err(unavailable())
                    }
                }
            })
        }));
    }

    // Jobs and mail.
    #[cfg(feature = "jobs")]
    #[allow(unused_mut)]
    let mut jobs_parts = Some(crate::jobs::parts(&site, cfg, &pools, &public_url)?);
    // The Site maintenance page's actions (D039): they need this process's
    // publisher, so only a server with one runs them.
    #[cfg(all(feature = "jobs", feature = "admin", feature = "publish"))]
    if let (Some(parts), Some(p)) = (&mut jobs_parts, &publisher) {
        let cdn = parts
            .cdn
            .clone()
            .map(|purge| (purge, cfg.cache.cdn.clone()));
        crate::maintenance::register(
            &mut parts.handlers,
            engine_jobs::Jobs::new(db.clone()),
            p.clone(),
            cdn,
            #[cfg(feature = "search")]
            search.clone(),
        );
    }
    #[cfg(feature = "jobs")]
    if let Some(p) = &jobs_parts {
        reg.set_workers(p.config.workers);
        reg.enable(Compartment::Jobs);
        let kinds = p.handlers.kinds();
        for k in &kinds {
            reg.enable(Compartment::for_job(k));
        }
    }
    // `engine dev`: mail is kept and shown, never sent.
    #[cfg(feature = "mail")]
    if let (Some(d), Some(p)) = (&dev, &jobs_parts) {
        d.tools.capture_mail(&p.mailer);
        say!(
            "Mail is captured, not sent: {}",
            d.tools.url(&format!("http://{addr}"), "/_engine/dev/mail/")
        );
    }
    // The test client: mail is kept, never sent.
    #[cfg(feature = "mail")]
    if let (Some(c), Some(p)) = (w.capture.clone(), &jobs_parts) {
        p.mailer.capture_into(c);
    }
    #[cfg(feature = "mail")]
    let mailer: Option<engine_mail::Mailer> = jobs_parts
        .as_ref()
        .map(|p| p.mailer.clone())
        .filter(|m| m.configured());
    #[cfg(feature = "mail")]
    if jobs_parts.is_some() && mailer.is_none() && !quiet {
        eprintln!(
            "note: no SMTP server configured (set {} and [mail] from); account messages go to \
             this log, and queued mail waits",
            engine_mail::SMTP_URL_ENV
        );
    }

    // Accounts, the admin and request mode.
    #[cfg(feature = "auth")]
    let auth = {
        #[allow(unused_mut)]
        let mut notifier: Arc<dyn engine_auth::AccountNotifier> =
            Arc::new(engine_auth::LogNotifier);
        #[cfg(feature = "mail")]
        if let Some(m) = &mailer {
            notifier = Arc::new(engine_mail::MailNotifier { mailer: m.clone() });
        }
        let auth = engine_auth::Auth::new(
            pools.clone(),
            w.auth_cfg,
            &cfg.site.name,
            &public_url,
            notifier,
        );
        #[cfg(feature = "forms")]
        if let Some(store) = extras.forms.as_ref().and_then(|f| f.store()) {
            auth.set_consents(Arc::new(crate::formhooks::OwnConsents(
                engine_forms::Consents::new(store.db().clone()),
            )));
        }
        // People may ask for a copy of their own data where jobs run.
        #[cfg(all(feature = "admin", feature = "jobs"))]
        if jobs_parts.is_some() {
            let jobs = engine_jobs::Jobs::new(pools.site.clone());
            auth.set_export_queue(Arc::new(move |id| {
                let jobs = jobs.clone();
                Box::pin(async move { engine_admin::privacy::enqueue(&jobs, id).await })
            }));
        }
        let n = rt.block_on(auth.check_totp_storage())?;
        if n > 0 {
            say!("Encrypted {n} two-factor secret(s) stored by an earlier version.");
        }
        rt.block_on(auth.check_sealing())?;
        // What a process that stopped after an account change left behind.
        if let Err(e) = rt.block_on(auth.relay_outbox()) {
            eprintln!("auth: the outbox will be relayed later: {e:#}");
        }
        // Account fields stored before the site had a key; and say early
        // that a key service doesn't answer. The site serves either way.
        if auth.user_keys().ring().is_some() {
            let a = auth.clone();
            background.push(rt.spawn(async move {
                let ready = match a.user_keys().ring() {
                    // And have the key accounts are found by at hand.
                    Some(r) => match r.writer().current().await {
                        Ok(_) => a.user_keys().index().await.map(drop),
                        Err(e) => Err(e),
                    },
                    None => Ok(()),
                };
                let sealed = match ready {
                    Ok(()) => a.user_keys().seal_stored().await,
                    Err(e) => Err(e),
                };
                match sealed {
                    Ok(0) => {}
                    Ok(n) => eprintln!("auth: sealed {n} account field(s) stored in plain text"),
                    Err(e) => eprintln!(
                        "auth: account fields can't be sealed now (new ones are not stored, \
                         old ones stay as they are): {e:#}"
                    ),
                }
            }));
        }
        auth
    };
    #[cfg(feature = "auth")]
    let alerts = auth.clone();
    // The separate admin origin and its black-hole door: sorts every
    // request by host; the live devices are kept in memory (reloaded each
    // minute for revocations made by other processes).
    #[cfg(feature = "auth")]
    if let Some(door) = auth.door() {
        auth.relying_party()?;
        rt.block_on(auth.door_reload())?;
        if let Some(d) = &config.defense {
            door.set_defense(d.clone());
        }
        config.door = Some(door.clone());
        let a = auth.clone();
        background.push(rt.spawn(async move {
            let mut every = tokio::time::interval(std::time::Duration::from_secs(60));
            every.tick().await;
            loop {
                every.tick().await;
                if let Err(e) = a.door_reload().await {
                    engine_core::log::error(&format!("door: reloading devices: {e:#}"));
                }
            }
        }));
    }
    // Live regions: one hub per process, sized by the machine
    // (DECISIONS.md, "Real-time"); open streams keep the site awake only
    // when the hosting admin says so.
    #[cfg(feature = "realtime")]
    let live = engine_realtime::Hub::from_limits();
    // Feature flags, read from memory by run-time code and reloaded in
    // the background; the credentials, decrypted once (DECISIONS.md,
    // "Agency operations"). Credentials the key cannot open stop the start.
    let flags = rt.block_on(engine_lifecycle::flags::Flags::load(&db))?;
    background.push(rt.spawn(refresh_flags(flags.clone(), db.clone())));
    let credentials = {
        let key = crate::ops::site_key(&site)?;
        rt.block_on(engine_lifecycle::credentials::Credentials::load(
            &db,
            key.as_ref(),
        ))?
    };
    if !credentials.is_empty() {
        say!("Credentials: {} loaded.", credentials.len());
    }
    #[cfg(feature = "mail")]
    if let Some(p) = &jobs_parts {
        crate::mail::set_signing(&p.mailer, &credentials);
    }
    // What the site crate's handlers and hooks get (App::route...).
    let app_cx = crate::app::Context::new(crate::app::ContextParts {
        db: db.clone(),
        flags: flags.clone(),
        credentials,
        site: site.clone(),
        public_url: public_url.clone(),
        current: current.clone(),
        #[cfg(feature = "auth")]
        auth: auth.clone(),
        #[cfg(feature = "mail")]
        mailer: mailer.clone(),
        #[cfg(feature = "realtime")]
        live: live.clone(),
    });
    #[cfg(any(feature = "auth", feature = "forms"))]
    let rm = crate::request::RequestMode {
        current: current.clone(),
        csrf: anon,
        db: db.clone(),
        // As many as the pages' share of the pool (each render holds a
        // connection): the others wait here, as tasks, not on a thread.
        renders: Arc::new(tokio::sync::Semaphore::new(
            Compartment::Pages.pool_share(db.max_connections()) as usize,
        )),
        published: output.clone(),
        #[cfg(feature = "auth")]
        auth: Some(auth.clone()),
        compartments: reg.clone(),
    };
    #[cfg(any(feature = "auth", feature = "forms"))]
    reg.enable(Compartment::Pages);
    #[cfg(feature = "auth")]
    {
        #[cfg(feature = "admin")]
        let ui = if admin_parts.is_some() {
            engine_admin::ui(&cfg.site.name)
        } else {
            Arc::new(engine_auth::web::Ui::new(
                &cfg.site.name,
                EXTRA_TEMPLATES,
                &[],
            ))
        };
        #[cfg(not(feature = "admin"))]
        let ui = Arc::new(engine_auth::web::Ui::new(
            &cfg.site.name,
            EXTRA_TEMPLATES,
            &[],
        ));
        #[cfg(feature = "admin")]
        let home = if admin_parts.is_some() {
            "/admin/"
        } else {
            "/"
        };
        #[cfg(not(feature = "admin"))]
        let home = "/";
        // Apps that act for an account (`[api.oauth]`). What it can't use
        // stops the start: it was turned on to be relied on.
        #[cfg(feature = "oauth")]
        let oauth = match engine_api::ApiConfig::from_site(cfg.api.as_ref()) {
            Ok(c) if c.oauth.enabled && api_parts.is_some() => {
                Some(engine_api::oauth::OAuth::new(auth.clone(), c.oauth)?)
            }
            _ => None,
        };
        #[cfg(feature = "oauth")]
        let apps_page = oauth.as_ref().map(|_| engine_api::oauth::web::CONNECTED);
        #[cfg(not(feature = "oauth"))]
        let apps_page = None;
        let web = engine_auth::web::Web {
            auth: auth.clone(),
            ui,
            home: home.into(),
            apps_page,
        };
        #[cfg(feature = "oauth")]
        let consent_ui = web.ui.clone();
        // Visitors' sign-in (its UI files are served whatever its state).
        #[allow(unused_mut)]
        let mut app = cm::guard_except(
            engine_auth::web::router(web.clone()),
            &reg,
            Compartment::SignIn,
            &["/_engine/ui/"],
        );
        #[cfg(feature = "oidc")]
        if !auth.oidc_providers().is_empty() {
            let oidc = engine_auth::oidc::Oidc::new(auth.oidc_providers())?;
            app = app.merge(cm::guard(
                engine_auth::oidc::router(web.clone(), oidc),
                &reg,
                Compartment::SignIn,
            ));
            let names: Vec<&str> = auth
                .oidc_providers()
                .iter()
                .map(|p| p.name.as_str())
                .collect();
            say!("Single sign-on with: {}", names.join(", "));
        }
        // Among the API's requests: a provider that sends its whole directory
        // must not hold up people signing in.
        #[cfg(feature = "roles")]
        if auth.config().scim.enabled {
            app = app.merge(cm::guard(
                engine_auth::scim::web::router(auth.clone()),
                &reg,
                Compartment::Api,
            ));
            say!("SCIM at http://{addr}{}/", engine_auth::scim::web::BASE);
        }
        #[cfg(all(feature = "saml", not(feature = "jobs")))]
        if let Some(f) = auth.saml_federations().first() {
            anyhow::bail!(
                "[[auth.saml_federation]] `{}`: fetching metadata needs the `jobs` feature",
                f.name
            );
        }
        #[cfg(feature = "saml")]
        if !(auth.saml_providers().is_empty() && auth.saml_federations().is_empty()) {
            app = app.merge(cm::guard(
                engine_auth::saml::router(web.clone()),
                &reg,
                Compartment::SignIn,
            ));
            let names: Vec<&str> = auth
                .saml_providers()
                .iter()
                .map(|p| p.name.as_str())
                .chain(auth.saml_federations().iter().map(|f| f.name.as_str()))
                .collect();
            say!("Single sign-on (SAML) with: {}", names.join(", "));
        }
        #[cfg(feature = "admin")]
        if let Some((store, content)) = admin_parts {
            // The site's half of the control room: the gate in front of
            // every public request, the levers and readings behind the
            // control socket, on the reserved pool. Operators reach it
            // through the room's capsule (D010), never on this listener.
            let c = crate::control::ControlRoom::new(crate::control::Parts {
                site: site.clone(),
                site_name: cfg.site.name.clone(),
                public_url: public_url.clone(),
                cfg: cfg.control.clone(),
                reg: reg.clone(),
                pools: pools.clone(),
                secure_cookie: auth.config().cookie_secure,
                behind_proxy: auth.config().behind_proxy,
                auth_cfg: auth.config().clone(),
                #[cfg(feature = "publish")]
                publisher: publisher.clone(),
                cdn: cfg.cache.cdn.clone(),
                flags: flags.clone(),
            })?;
            let sharing = engine_admin::sharing::Sharing::new(store.clone(), site.clone());
            #[cfg(feature = "media")]
            let sharing = sharing.with_media(extras.media.clone());
            c.set_sharing(sharing.clone(), rt.clone());
            #[allow(unused_mut)]
            let mut admin = engine_admin::Admin::new(web, store, content.clone())
                .with_sharing(sharing)
                .with_output(output.clone())
                .with_site_dir(site.clone())
                .with_design(engine_admin::design::Design::new(
                    &crate::components::catalogue(&site)?.to_json(),
                    &crate::components::tokens(&site)?,
                ))
                // The site's own readings, read-only (D032).
                .with_readings(c.clone());
            #[cfg(feature = "forms")]
            if let Some(f) = &extras.forms {
                admin = admin.with_forms(f.clone());
            }
            #[cfg(feature = "media")]
            if let Some(m) = &extras.media {
                admin = admin.with_media(m.clone());
            }
            #[cfg(feature = "jobs")]
            if jobs_parts.is_some() {
                admin = admin.with_jobs(engine_jobs::Jobs::new(db.clone()));
                // The purge by tag runs where the maintenance jobs do: a
                // server with a publisher (D039).
                #[cfg(feature = "publish")]
                if jobs_parts.as_ref().is_some_and(|p| p.cdn.is_some()) && publisher.is_some() {
                    admin = admin.with_cdn_purge();
                }
            }
            #[cfg(feature = "payments")]
            if let Some(shop) = &extras.shop {
                admin = admin.with_orders(
                    engine_payments::OrderStore::new(db.clone()),
                    shop.running.clone(),
                );
            }
            #[cfg(feature = "api")]
            {
                admin = admin.with_api_tokens(engine_api::TokenStore::new(pools.users().clone()));
            }
            #[cfg(feature = "oauth")]
            if let Some(o) = &oauth {
                admin = admin.with_oauth(o.clone());
            }
            #[cfg(any(feature = "workflow", feature = "visual-editor"))]
            {
                let preview: Arc<dyn engine_admin::preview::Preview> =
                    Arc::new(crate::preview::Preview {
                        rm: rm.clone(),
                        content,
                        public_url: public_url.clone(),
                        overlays: Default::default(),
                    });
                // This server's job workers check due releases with it.
                #[cfg(all(feature = "workflow", feature = "jobs"))]
                if let Some(p) = &jobs_parts {
                    let _ = p.preview.set(preview.clone());
                }
                admin = admin.with_preview(preview);
            }
            app = app.merge(cm::guard(
                engine_admin::router(admin),
                &reg,
                Compartment::Editing,
            ));
            say!("Admin at http://{addr}/admin/");
            config.gate = Some(c.gate().clone());
            control = Some(c);
        }
        #[cfg(feature = "api")]
        if let Some((store, content)) = api_parts {
            // A configuration it cannot use leaves the API off (the rest
            // starts): `[api]` is read again at the next start.
            match engine_api::ApiConfig::from_site(cfg.api.as_ref()) {
                Ok(api_cfg) => {
                    #[cfg(feature = "oauth")]
                    let types = store.clone();
                    let api = engine_api::web::Api::new(auth.clone(), store, content, api_cfg);
                    #[cfg(feature = "oauth")]
                    let api = match oauth {
                        Some(o) => {
                            use engine_api::oauth::web as ow;
                            let w = ow::Web::new(o.clone(), consent_ui, types);
                            // Consent is part of signing in; what apps call
                            // is among the API's requests.
                            app = app
                                .merge(cm::guard(ow::people(w.clone()), &reg, Compartment::SignIn))
                                .merge(cm::guard(ow::apps(w), &reg, Compartment::Api));
                            say!("Apps may ask for access: {}{}", o.issuer(), ow::METADATA);
                            api.with_oauth(o)
                        }
                        None => api,
                    };
                    app = app.merge(cm::guard(
                        engine_api::web::router(api),
                        &reg,
                        Compartment::Api,
                    ));
                    say!("JSON API at http://{addr}/api/v1/");
                }
                Err(e) => {
                    eprintln!("the JSON API did not start: {e:#}");
                    reg.start_failed(Compartment::Api, format!("{e:#}"));
                    app = app.merge(cm::guard(
                        cm::Late::default().router(Compartment::Api, &["/api/"]),
                        &reg,
                        Compartment::Api,
                    ));
                }
            }
        }
        // The mail provider's signed webhooks: received mail, bounces and
        // complaints (only with ENGINE_MAIL_WEBHOOK_SECRET set).
        #[cfg(feature = "mail")]
        if let Some(p) = &jobs_parts
            && let Some(r) = engine_mail::web::router(
                engine_jobs::Jobs::new(db.clone()),
                p.mailer.config().inbound.clone(),
                None,
            )
        {
            app = app.merge(cm::guard(r, &reg, Compartment::Mail));
            say!(
                "Mail webhooks: {0}/_engine/mail/inbound/ and {0}/_engine/mail/events/",
                public_url.trim_end_matches('/')
            );
        }
        #[cfg(feature = "payments")]
        if let Some(shop) = &extras.shop {
            // A shop that cannot start (no provider key, a provider that
            // refuses its settings) is off and tried again; the rest of the
            // site starts (DECISIONS.md, "Compartments: the core").
            let late = cm::Late::default();
            let start = {
                let (db, shop, auth, site_name, public_url, late) = (
                    db.clone(),
                    shop.clone(),
                    auth.clone(),
                    cfg.site.name.clone(),
                    public_url.clone(),
                    late.clone(),
                );
                move || -> anyhow::Result<&'static str> {
                    let provider = engine_payments::provider(&shop.config)?;
                    let payments = engine_payments::Payments::new(
                        db.clone(),
                        provider,
                        shop.catalogue.clone(),
                        shop.config.clone(),
                        &public_url,
                    )?;
                    let name = payments.provider().name();
                    let _ = shop.running.set(payments.clone());
                    if !late.is_set() {
                        late.set(engine_payments::web::router(
                            payments,
                            auth.clone(),
                            anon,
                            &site_name,
                        ));
                    }
                    Ok(name)
                }
            };
            app = app.merge(cm::guard(
                late.router(
                    Compartment::Payments,
                    &["/_engine/shop/", "/_engine/payments/", "/account/payments/"],
                ),
                &reg,
                Compartment::Payments,
            ));
            let started = if reg.state(Compartment::Payments) == Some(cm::State::Off) {
                // Its migrations are pending: started once they are applied.
                let migrated =
                    crate::compartments::migration_starter(&pools, &site, Compartment::Payments);
                let start = Arc::new(start.clone());
                reg.set_starter(
                    Compartment::Payments,
                    Arc::new(move || {
                        let (migrated, start) = (migrated.clone(), start.clone());
                        Box::pin(async move {
                            migrated().await?;
                            start().map(|_| ()).map_err(|e| format!("{e:#}"))
                        })
                    }),
                );
                None
            } else {
                match start() {
                    Ok(name) => Some(name),
                    Err(e) => {
                        eprintln!("the shop did not start: {e:#}");
                        reg.start_failed(Compartment::Payments, format!("{e:#}"));
                        let start = Arc::new(start);
                        reg.set_starter(
                            Compartment::Payments,
                            Arc::new(move || {
                                let start = start.clone();
                                Box::pin(async move {
                                    start().map(|_| ()).map_err(|e| format!("{e:#}"))
                                })
                            }),
                        );
                        None
                    }
                }
            };
            if let Some(name) = started {
                say!(
                    "Payments: provider `{name}`, webhooks to {}/_engine/payments/webhook/{name}/",
                    public_url.trim_end_matches('/')
                );
                if name == "fake" {
                    eprintln!(
                        "warning: the FAKE payment provider is on ({}=1): no money moves and every \
                     payment succeeds when asked to. Never use it for a live shop.",
                        engine_payments::FAKE_ENV
                    );
                }
                if !workers && !quiet {
                    eprintln!(
                        "note: payment events are applied to orders by job workers; with \
                     --no-workers, run `engine jobs work` alongside"
                    );
                }
            }
        }
        if rt.block_on(auth.user_count())? == 0 {
            say!(
                "No accounts yet. Create the first administrator with:\n  engine user create --site {} --email you@example.org",
                site.display()
            );
        }
        app_router = Some(app);
    }
    #[cfg(any(feature = "auth", feature = "forms"))]
    {
        config.on_request = Some(rm.clone().handler());
    }
    #[cfg(feature = "forms")]
    if let Some(forms) = &extras.forms {
        let hooks = Arc::new(crate::formhooks::FormHooks {
            rm: rm.clone(),
            app: app_cx.clone(),
            #[cfg(feature = "mail")]
            mailer: mailer.clone(),
            public_url: public_url.clone(),
        });
        // The same spool (and outage limit) as during the start.
        idle_spool = Some(spool.clone());
        forms.set_spool(spool.clone());
        if let Some(early) = &offline_forms {
            forms.share_outage_limit(early);
        }
        // So that the next start can take posts before the database.
        if let Err(e) = forms.remember_stamp_key() {
            eprintln!("forms: keeping the stamp key in the spool's folder: {e:#}");
        }
        background.push(rt.spawn(engine_forms::web::replay_forever(
            forms.clone(),
            hooks.clone(),
        )));
        let r = cm::guard(
            engine_forms::web::router(forms.clone(), hooks, anon),
            &reg,
            Compartment::Forms,
        );
        app_router = Some(match app_router {
            Some(a) => a.merge(r),
            None => r,
        });
    }
    #[cfg(any(feature = "auth", feature = "forms"))]
    let _ = behind_proxy;
    #[cfg(feature = "media")]
    if let Some(m) = &extras.media {
        background.push(rt.spawn(engine_media::partial::sweep_forever(m.clone())));
        if let Some((url, _)) = m.user_content() {
            config.user_content = engine_core::usercontent::UserContent::new(
                url,
                engine_media::web::user_content_router(m.clone()),
            )
            .map(Arc::new);
        }
        let r = engine_media::web::router(m.clone());
        app_router = Some(match app_router {
            Some(a) => a.merge(r),
            None => r,
        });
    }
    // Health: anyone gets the status only (`ok` or `degraded`, 200 or
    // 503), with no error text. The detail (the database's last error,
    // outages, probes, the form spool) is for a caller on this machine that
    // did not come through a proxy, or one with ENGINE_HEALTH_TOKEN as a
    // bearer token. `?check` probes the database, at most once per
    // HEALTH_PROBE_EVERY whoever asks; otherwise the last known state is
    // reported without a query.
    {
        let pools = pools.clone();
        #[cfg(feature = "forms")]
        let spool = extras.forms.as_ref().and_then(|f| f.spool().cloned());
        #[cfg(feature = "realtime")]
        let live = live.clone();
        let token = std::env::var(HEALTH_TOKEN_ENV)
            .ok()
            .filter(|t| t.len() >= 16);
        let health_reg = reg.clone();
        let audit_export = crate::audit_export::Health::new(current().config());
        #[cfg(feature = "admin")]
        let health_control = control.clone();
        let r = axum::Router::new().route(
            "/_engine/health",
            axum::routing::get(
                move |q: axum::extract::RawQuery,
                      peer: axum::extract::ConnectInfo<SocketAddr>,
                      headers: axum::http::HeaderMap| {
                    let pools = pools.clone();
                    #[cfg(feature = "forms")]
                    let spool = spool.clone();
                    #[cfg(feature = "realtime")]
                    let live = live.clone();
                    let token = token.clone();
                    let reg = health_reg.clone();
                    let audit_export = audit_export.clone();
                    #[cfg(feature = "admin")]
                    let control = health_control.clone();
                    async move {
                        let params: Vec<&str> =
                            q.0.as_deref()
                                .map(|q| q.split('&').collect())
                                .unwrap_or_default();
                        if params.contains(&"check") {
                            check_databases(&pools).await;
                        }
                        // Asleep is a normal state, not a failure (and this
                        // never wakes it).
                        let ok = databases_reachable(&pools);
                        let detail = health_detail(peer.0, &headers, token.as_deref());
                        // The status follows the database: a compartment
                        // that is off is the site still working without
                        // that feature, not a reason to take it out of a
                        // load balancer. Each one's state is listed.
                        let st = pools.site.health().status();
                        let export = match &audit_export {
                            Some(h) if detail && st.up && !st.asleep => h.get(&pools.site).await,
                            _ => None,
                        };
                        if params.contains(&"format=text") {
                            let code = if ok {
                                axum::http::StatusCode::OK
                            } else {
                                axum::http::StatusCode::SERVICE_UNAVAILABLE
                            };
                            return (
                                code,
                                [
                                    (axum::http::header::CACHE_CONTROL, "no-store"),
                                    (
                                        axum::http::header::CONTENT_TYPE,
                                        "text/plain; charset=utf-8",
                                    ),
                                ],
                                crate::compartments::health_text(&reg, ok, detail)
                                    + &export
                                        .map(|s| format!("{}\n", crate::audit_export::summary(&s)))
                                        .unwrap_or_default(),
                            );
                        }
                        // Anyone else (a load balancer, a visitor) gets the
                        // status alone: which features exist and which are
                        // struggling is for the operators.
                        #[allow(unused_mut)]
                        let mut body = serde_json::json!({
                            "status": if ok { "ok" } else { "degraded" },
                        });
                        if detail {
                            let (parts, all_up) = crate::compartments::health(&reg);
                            body["features"] =
                                serde_json::json!(if all_up { "up" } else { "degraded" });
                            if let Some(m) = parts.as_object() {
                                for (k, v) in m {
                                    body[k] = v.clone();
                                }
                            }
                            body["database"] = database_health(&pools.site);
                            if let Some(users) = pools.split() {
                                body["users_database"] = database_health(users);
                            }
                            if let Some(s) = &export {
                                body["audit_export"] = serde_json::json!(s);
                            }
                            let sl = pools.site.health().sleep_status();
                            if sl.on {
                                body["database"]["sleep"] = serde_json::json!({
                                    "asleep": sl.asleep, "sleeps": sl.sleeps, "wakes": sl.wakes,
                                    "wake_failures": sl.wake_failures,
                                    "last_wake_ms": sl.last_wake_ms,
                                    "last_sleep_error": sl.last_sleep_error,
                                });
                            }
                            #[cfg(feature = "realtime")]
                            {
                                body["live"] = serde_json::json!(live.stats());
                            }
                            #[cfg(feature = "admin")]
                            if let Some(c) = &control {
                                body["control"] = c.health();
                            }
                            #[cfg(feature = "forms")]
                            if let Some(s) = &spool {
                                body["form_spool"] = serde_json::json!({
                                    "posts": s.len(), "bytes": s.used(),
                                    "limit_bytes": s.limit(), "quarantined": s.quarantined(),
                                });
                            }
                        }
                        let code = if ok {
                            axum::http::StatusCode::OK
                        } else {
                            axum::http::StatusCode::SERVICE_UNAVAILABLE
                        };
                        (
                            code,
                            [
                                (axum::http::header::CACHE_CONTROL, "no-store"),
                                (axum::http::header::CONTENT_TYPE, "application/json"),
                            ],
                            body.to_string(),
                        )
                    }
                },
            ),
        );
        let r = cm::guard(r, &reg, Compartment::Health);
        app_router = Some(match app_router {
            Some(a) => a.merge(r),
            None => r,
        });
    }
    // Liveness and readiness, for a load balancer in front of several
    // engine processes (DECISIONS.md, "Several engine nodes on one
    // database"). `/_engine/alive`: the process runs and answers (never a
    // query). `/_engine/ready`: it can serve this site: the database (each
    // of the two, with a users database) is
    // reachable (or asleep, which wakes on demand) or the published copy is
    // there to answer from; the schema is at this binary's level (no
    // pending migrations) and not ahead of it by a contract step it doesn't
    // know; not draining. Plain text, no detail.
    {
        let ready_db = pools.clone();
        let index = output.join("index.html");
        // Kept for the life of the process, so without their SQL.
        let migrations: std::sync::Arc<[_]> = crate::db::migrations_for(&site)?
            .into_iter()
            .map(engine_db::Migration::without_steps)
            .collect();
        let schema_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            rt.block_on(pools.pending(&migrations))
                .map(|p| p.is_empty())
                .unwrap_or(false),
        ));
        let ahead = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let last_look = std::sync::Arc::new(tokio::sync::Mutex::new(None::<std::time::Instant>));
        let text = |code: axum::http::StatusCode, body: &'static str| {
            (
                code,
                [
                    (axum::http::header::CACHE_CONTROL, "no-store"),
                    (
                        axum::http::header::CONTENT_TYPE,
                        "text/plain; charset=utf-8",
                    ),
                ],
                body,
            )
        };
        let r = axum::Router::new()
            .route(
                "/_engine/alive",
                axum::routing::get(
                    move || async move { text(axum::http::StatusCode::OK, "alive\n") },
                ),
            )
            .route(
                "/_engine/ready",
                axum::routing::get(move || {
                    let (db, index) = (ready_db.clone(), index.clone());
                    let (migrations, schema_ok) = (migrations.clone(), schema_ok.clone());
                    let (ahead, last_look) = (ahead.clone(), last_look.clone());
                    async move {
                        use axum::http::StatusCode;
                        use std::sync::atomic::Ordering;
                        let no = |why| text(StatusCode::SERVICE_UNAVAILABLE, why);
                        if engine_core::host::draining() {
                            return no("not ready: draining\n");
                        }
                        check_databases(&db).await;
                        let reachable = databases_reachable(&db);
                        if !reachable && !index.is_file() {
                            return no("not ready: database unreachable\n");
                        }
                        // Schema behind this binary (pending migrations),
                        // or ahead of it by a contract step it doesn't know
                        // (engine_db::migrate::ahead): looked at again at
                        // most every HEALTH_PROBE_EVERY; once current,
                        // "behind" isn't asked again.
                        if reachable {
                            let mut at = last_look.lock().await;
                            if at.is_none_or(|t| t.elapsed() >= HEALTH_PROBE_EVERY) {
                                *at = Some(std::time::Instant::now());
                                if !schema_ok.load(Ordering::Acquire)
                                    && let Ok(p) =
                                        engine_db::sleep::quietly(db.pending(&migrations)).await
                                {
                                    schema_ok.store(p.is_empty(), Ordering::Release);
                                }
                                if let Ok(a) =
                                    engine_db::sleep::quietly(db.ahead(&migrations)).await
                                {
                                    if !a.is_empty() && !ahead.load(Ordering::Acquire) {
                                        eprintln!(
                                            "readiness: the database has contract migrations \
                                             this binary doesn't know ({}); not ready until \
                                             it is upgraded",
                                            a.join(", ")
                                        );
                                    }
                                    ahead.store(!a.is_empty(), Ordering::Release);
                                }
                            }
                            if !schema_ok.load(Ordering::Acquire) {
                                return no("not ready: migrations pending\n");
                            }
                            if ahead.load(Ordering::Acquire) {
                                return no("not ready: database ahead of this binary\n");
                            }
                        }
                        text(StatusCode::OK, "ready\n")
                    }
                }),
            );
        let r = cm::guard(r, &reg, Compartment::Health);
        app_router = Some(match app_router {
            Some(a) => a.merge(r),
            None => r,
        });
    }
    // Live regions' event streams: public tags only (the content types'
    // and those the site crate declared public).
    #[cfg(feature = "realtime")]
    {
        let declared = crate::app::live_public();
        #[cfg(feature = "content")]
        let content = live_content.clone();
        let public = engine_realtime::Public::new(move |t: &engine_core::tags::CacheTag| {
            if declared
                .iter()
                .any(|p| engine_realtime::pattern_matches(p, t))
            {
                return true;
            }
            #[cfg(feature = "content")]
            if let Some(c) = &content {
                use engine_core::tags::CacheTag;
                let reg = c.registry();
                return match t {
                    CacheTag::Item { kind, .. } | CacheTag::Collection { kind } => {
                        reg.get(kind).is_some_and(|ty| !ty.singleton) || reg.is_vocabulary(kind)
                    }
                    CacheTag::Singleton { name } => reg.get(name).is_some_and(|ty| ty.singleton),
                };
            }
            let _ = t;
            false
        });
        if let Some(d) = &dev {
            d.tools.set_live_public(public.clone());
        }
        let r = cm::guard(
            engine_realtime::router(live.clone(), public),
            &reg,
            Compartment::Realtime,
        );
        app_router = Some(match app_router {
            Some(a) => a.merge(r),
            None => r,
        });
        // Changes another process published: its fragments are dropped
        // here too, so a region fetching again gets the new content.
        let cur = current.clone();
        live.set_evict(Arc::new(move |tags: &[String]| {
            if let Some(c) = cur().fragments() {
                c.evict(tags);
            }
        }));
        let l = live.clone();
        config.on_shutdown = Some(Arc::new(move || l.close(engine_core::host::idle_exited())));
    }
    // The site crate's handlers, beside the engine's routes (resolved now:
    // nothing is looked up per request that axum's router does not).
    if let Some(r) = crate::app::router(&app_cx) {
        let r = cm::guard(r, &reg, Compartment::App);
        say!(
            "Site handlers: {}",
            crate::app::registry().server.routes.len()
        );
        app_router = Some(match app_router {
            Some(a) => a.merge(r),
            None => r,
        });
    }
    // `engine dev`'s pages (requests, queries, mail).
    if let Some(d) = &dev {
        let r = d.tools.router();
        app_router = Some(match app_router {
            Some(a) => a.merge(r),
            None => r,
        });
    }
    // Languages: the engine's pages in the visitor's language, the
    // language switcher, and `/` choosing a language when every language
    // has a prefix (DECISIONS.md, "Internationalisation").
    let site_i18n = current().i18n().clone();
    {
        let secure = {
            #[cfg(feature = "auth")]
            {
                auth.config().cookie_secure
            }
            #[cfg(not(feature = "auth"))]
            {
                false
            }
        };
        let mut r = crate::i18n::router(site_i18n.clone(), secure);
        if let Some(root) = crate::i18n::root_redirect(site_i18n.clone()) {
            r = r.merge(root);
        }
        app_router = Some(match app_router {
            Some(a) => a.merge(r),
            None => r,
        });
    }
    let app_router = app_router.map(|a| crate::i18n::layer(a, site_i18n));
    // Every handler answers 503 itself when its error's chain says the
    // database is unavailable; this catches one that did not while the
    // database is known to be down.
    let health = pools.clone();
    config.app = app_router.map(|a| {
        a.layer(axum::middleware::map_response(
            move |mut r: axum::response::Response| {
                let health = health.clone();
                async move {
                    if r.status() == axum::http::StatusCode::INTERNAL_SERVER_ERROR
                        && health.is_down()
                    {
                        *r.status_mut() = axum::http::StatusCode::SERVICE_UNAVAILABLE;
                        let h = r.headers_mut();
                        h.insert(
                            axum::http::header::RETRY_AFTER,
                            axum::http::HeaderValue::from_static("30"),
                        );
                        h.insert(
                            axum::http::header::CACHE_CONTROL,
                            axum::http::HeaderValue::from_static("no-store"),
                        );
                    }
                    r
                }
            },
        ))
    });
    // The levers an operator left set, now that every compartment is
    // wired.
    #[cfg(feature = "admin")]
    if let Some(c) = &control {
        c.restore();
    }
    Ok(Wired {
        config,
        compartments: reg,
        #[cfg(feature = "auth")]
        alerts,
        #[cfg(feature = "admin")]
        control,
        background,
        own,
        ext,
        current,
        app_cx,
        #[cfg(feature = "publish")]
        publisher,
        #[cfg(feature = "search")]
        search,
        #[cfg(feature = "jobs")]
        jobs_parts,
        #[cfg(feature = "realtime")]
        live,
        #[cfg(feature = "forms")]
        form_spool: idle_spool,
    })
}

/// The task that follows a publisher's batch reports, beside the publish
/// path: the search index reindexes the changed items, the fragment cache
/// (and request pages' ETags) drops what they touched, then live regions
/// are told (here and, through `NOTIFY`, in the other engine processes).
/// `serve` runs it; so does the test client (`testing`).
#[cfg(feature = "publish")]
pub(crate) fn spawn_reports(
    p: &engine_publish::Publisher,
    reg: Arc<Registry>,
    cur: CurrentRenderer,
    #[cfg(feature = "search")] search: Option<engine_search::SearchIndex>,
    #[cfg(feature = "realtime")] live: engine_realtime::Hub,
    #[allow(unused_variables)] db: engine_db::Db,
) -> tokio::task::JoinHandle<()> {
    let mut reports = p.subscribe();
    #[cfg(feature = "jobs")]
    let purge_db = db.clone();
    #[cfg(feature = "realtime")]
    let live_db = db;
    tokio::spawn(async move {
        while let Ok(r) = reports.recv().await {
            // A page that failed kept its old file: reported, not counted
            // against the publisher (the other pages went out).
            for e in &r.errors {
                reg.report(Compartment::Publish, e.clone());
            }
            #[allow(unused_mut)]
            let mut changed = r.tags.clone();
            // The search index follows the same change feed.
            #[cfg(feature = "search")]
            if let Some(s) = &search {
                let mut reindexed = false;
                for t in &r.tags {
                    let mut parts = t.splitn(3, ':');
                    if let (Some("i"), Some(ty), Some(id)) =
                        (parts.next(), parts.next(), parts.next())
                        && let Ok(id) = id.parse::<i64>()
                    {
                        reindexed = true;
                        if let Err(e) = s.reindex_item(ty, id).await {
                            eprintln!("search: indexing {ty} #{id}: {e:#}");
                        }
                    }
                }
                // Results pages recorded `c:search`: any reindexed
                // item may change them (after the index has it).
                if reindexed {
                    changed.push("c:search".into());
                }
            }
            // The fragment cache (and the ETags of request pages)
            // drops what the change touched.
            // The Site maintenance page's "clear caches" (D039) drops them
            // all too, but purges nothing at the CDN.
            let everything = r.reason == "rebuild"
                || r.reason == "templates changed"
                || r.reason == engine_publish::CACHES_CLEARED;
            if let Some(c) = cur().fragments() {
                if everything {
                    c.clear();
                } else {
                    c.evict(&changed);
                }
            }
            // Then live regions fetch again, here and in the other
            // engine processes (which drop their fragments too).
            #[cfg(feature = "realtime")]
            {
                let sent = if everything {
                    live.reset(&live_db).await
                } else {
                    live.change(&live_db, &changed).await
                };
                if let Err(e) = sent {
                    eprintln!("live: telling the other engine processes: {e:#}");
                }
            }
            // And the CDN purges what the change touched (`[cache.cdn]
            // purge`): queued, never waited for here.
            #[cfg(feature = "jobs")]
            {
                let renderer = cur();
                let cdn = &renderer.config().cache.cdn;
                if cdn.enabled
                    && cdn.purge != engine_core::cdn::PurgeKind::None
                    && r.reason != engine_publish::CACHES_CLEARED
                {
                    let all = r.reason == "templates changed"
                        || (r.reason == "rebuild" && r.tags.is_empty());
                    let (db, cdn, changed) = (purge_db.clone(), cdn.clone(), changed.clone());
                    tokio::spawn(async move {
                        crate::jobs::queue_purge(&db, &cdn, &changed, all).await;
                    });
                }
            }
            if !r.is_empty() {
                println!("{}", r.summary());
            }
        }
    })
}

/// Templates of the engine's pages besides `engine-auth`'s, in a server
/// without the admin (which brings its own).
#[cfg(all(feature = "auth", feature = "oauth"))]
const EXTRA_TEMPLATES: &[&include_dir::Dir<'static>] = &[&engine_api::oauth::TEMPLATES];
#[cfg(all(feature = "auth", not(feature = "oauth")))]
const EXTRA_TEMPLATES: &[&include_dir::Dir<'static>] = &[];

/// The bearer token that unlocks the health endpoint's detail for callers
/// elsewhere (at least 16 characters; unset: only local callers see it).
const HEALTH_TOKEN_ENV: &str = "ENGINE_HEALTH_TOKEN";

/// `/_engine/health?check` probes the database at most this often.
const HEALTH_PROBE_EVERY: Duration = Duration::from_secs(10);

/// Whether a health request may see the detail: a loopback caller that did
/// not come through a proxy (no forwarding headers; the shipped Caddy
/// configuration always adds them), or the right bearer token.
fn health_detail(peer: SocketAddr, headers: &axum::http::HeaderMap, token: Option<&str>) -> bool {
    use axum::http::header;
    if let (Some(want), Some(got)) = (
        token,
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer ")),
    ) {
        // Constant time in the token's content.
        let same = want.len() == got.len()
            && want
                .bytes()
                .zip(got.bytes())
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0;
        if same {
            return true;
        }
    }
    // `x-forwarded-proto` too: the edge always sends it, and sends no
    // `x-forwarded-for` when it could not name the client.
    let proxied = [
        "x-forwarded-for",
        "forwarded",
        "x-real-ip",
        "x-forwarded-proto",
    ]
    .iter()
    .any(|h| headers.contains_key(*h));
    peer.ip().is_loopback() && !proxied
}

/// Watch `templates/`, `content/` and `static/` and call `reload` after edits
/// (debounced). Type files and `site.toml` need a restart; say so.
fn watch_sources(
    site: &Path,
    output: &Path,
    command: &'static str,
    reload: impl Fn() + Send + 'static,
) -> Result<notify::RecommendedWatcher> {
    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })
    .context("starting the file watcher")?;
    watcher
        .watch(site, RecursiveMode::Recursive)
        .with_context(|| format!("watching {}", site.display()))?;
    let site: PathBuf = site.to_path_buf();
    let output = output.to_path_buf();
    std::thread::spawn(move || {
        let kind = |p: &Path| -> Option<&'static str> {
            if p.starts_with(&output) {
                return None;
            }
            let rel = p.strip_prefix(&site).ok()?;
            let name = rel.file_name()?.to_string_lossy();
            if name.starts_with('.') || name.ends_with('~') || name.ends_with(".swp") {
                return None;
            }
            match rel.components().next()?.as_os_str().to_str()? {
                // `static/` too: its files' hashed names are in the pages.
                "templates" | "content" | "static" => Some("reload"),
                "types" | "site.toml" | "migrations" | "forms" => Some("restart"),
                // An app crate's Rust code: its binary has to be built again.
                "src" | "Cargo.toml" if site.join("Cargo.toml").is_file() => Some("rust"),
                _ => None,
            }
        };
        while let Ok(res) = rx.recv() {
            let Ok(ev) = res else { continue };
            if matches!(ev.kind, notify::EventKind::Access(_)) {
                continue;
            }
            let kinds: Vec<&str> = ev.paths.iter().filter_map(|p| kind(p)).collect();
            if kinds.is_empty() {
                continue;
            }
            let mut restart = kinds.contains(&"restart");
            let mut reload_needed = kinds.contains(&"reload");
            let mut rust = kinds.contains(&"rust");
            while let Ok(Ok(more)) = rx.recv_timeout(Duration::from_millis(200)) {
                for p in &more.paths {
                    match kind(p) {
                        Some("restart") => restart = true,
                        Some("reload") => reload_needed = true,
                        Some("rust") => rust = true,
                        _ => {}
                    }
                }
            }
            if restart {
                eprintln!(
                    "site.toml, types/, forms/ or migrations/ changed: restart `{command}` to \
                     use them (after `engine types sync` and `engine migrate` if types changed)"
                );
            }
            if rust {
                eprintln!(
                    "the site crate's Rust code changed: it runs from its compiled binary, so \
                     stop this server and run `cargo run -- {}` again (or keep `cargo watch -x \
                     'run -- {0}'` running, which does that on every save)",
                    command.trim_start_matches("engine ")
                );
            }
            if reload_needed {
                println!("Templates or content changed; reloading.");
                reload();
            }
        }
    });
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    #[test]
    fn health_detail_only_for_local_callers_or_the_token() {
        let local: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let remote: SocketAddr = "203.0.113.9:5000".parse().unwrap();
        let none = HeaderMap::new();
        assert!(health_detail(local, &none, None));
        assert!(!health_detail(remote, &none, None));
        // Through the front door: loopback peer, but forwarded.
        let mut fwd = HeaderMap::new();
        fwd.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.9"));
        assert!(!health_detail(local, &fwd, None));
        // Through the edge with the client unknown: no `x-forwarded-for`.
        let mut edge = HeaderMap::new();
        edge.insert("x-forwarded-proto", HeaderValue::from_static("http"));
        assert!(!health_detail(local, &edge, None));
        let tok = "health token, long enough";
        let mut auth = HeaderMap::new();
        auth.insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {tok}")).unwrap(),
        );
        assert!(health_detail(remote, &auth, Some(tok)));
        assert!(!health_detail(
            remote,
            &auth,
            Some("another token, long enough")
        ));
        assert!(!health_detail(remote, &auth, None));
    }
}
