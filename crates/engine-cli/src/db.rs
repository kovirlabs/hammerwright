//! The database connection and migration list shared by the commands of
//! database-backed features (`content`, `auth`, `forms`, `jobs`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use engine_core::builder;
use engine_db::{Databases, Db, DbConfig, Migration, Pools, migrate};

/// Every migration this binary knows for a site, in order: the engine's
/// (per compiled feature), then the site's own.
pub fn migrations_for(site: &Path) -> Result<Vec<Migration>> {
    let mut all = embedded_migrations();
    all.extend(migrate::site_migrations(site)?);
    // Shared migrations (`records/`) come with several features: once.
    let mut seen = std::collections::HashSet::new();
    all.retain(|m| seen.insert(m.id.clone()));
    Ok(all)
}

/// The migrations in this binary: the engine's, then the site crate's.
pub(crate) fn embedded_migrations() -> Vec<Migration> {
    #[allow(unused_mut)]
    let mut all: Vec<Migration> = Vec::new();
    #[cfg(feature = "content")]
    all.extend(engine_content::migrations());
    #[cfg(feature = "publish")]
    all.extend(engine_publish::migrations());
    #[cfg(feature = "auth")]
    all.extend(engine_auth::migrations());
    #[cfg(feature = "workflow")]
    all.extend(engine_admin::workflow_migrations());
    #[cfg(feature = "forms")]
    all.extend(engine_forms::migrations());
    #[cfg(feature = "jobs")]
    all.extend(engine_jobs::migrations());
    #[cfg(feature = "media")]
    all.extend(engine_media::migrations());
    #[cfg(all(feature = "media", feature = "content"))]
    all.extend(engine_media::change_log_migrations());
    #[cfg(feature = "search")]
    all.extend(engine_search::migrations());
    #[cfg(feature = "api")]
    all.extend(engine_api::migrations());
    #[cfg(feature = "payments")]
    all.extend(engine_payments::migrations());
    // The audit log (content brings it with its own).
    #[cfg(not(feature = "content"))]
    all.extend(engine_lifecycle::migrations());
    #[cfg(feature = "jobs")]
    all.extend(engine_webhooks::migrations());
    #[cfg(feature = "mail")]
    all.extend(engine_mail::migrations());
    // A site crate's own (App::migration).
    all.extend(crate::app::registry().server.migrations.iter().cloned());
    all
}

/// A runtime plus a site's database connections.
pub struct Conn {
    pub rt: tokio::runtime::Runtime,
    /// The site's own database (`pools.site`).
    pub db: Db,
    /// Both databases, when accounts have one of their own.
    pub pools: Pools,
    pub site: PathBuf,
}

/// The settings of the site's own database, if it names one.
pub fn db_config(site: &Path) -> Result<Option<DbConfig>> {
    Ok(databases(site)?.map(|d| d.site))
}

/// The settings of the site's databases, if it names one.
pub fn databases(site: &Path) -> Result<Option<Databases>> {
    let (cfg, _) = builder::load_config(site)?;
    Databases::from_site(cfg.database.as_ref())
}

pub fn connect(site: &Path) -> Result<Conn> {
    connect_as(site, false)
}

/// [`connect`] as the schema's owner (`ENGINE_DATABASE_OWNER_URL`, else the
/// usual login): for `engine migrate` and its rollback only.
fn connect_owner(site: &Path) -> Result<Conn> {
    connect_as(site, true)
}

fn connect_as(site: &Path, owner: bool) -> Result<Conn> {
    let (cfg, warnings) = builder::load_config(site)?;
    for w in warnings {
        eprintln!("warning: {w}");
    }
    let section = cfg.database.as_ref();
    warn_ignored_users_url(section);
    let dbc = if owner {
        Databases::owner_from_site(section)?
    } else {
        Databases::from_site(section)?
    };
    let dbc = dbc.with_context(|| {
        format!(
            "this command needs the site's database: set {} or `[database] url` in site.toml",
            engine_db::config::URL_ENV
        )
    })?;
    let rt = crate::runtime()?;
    let pools = rt
        .block_on(Pools::connect(&dbc))
        .map_err(|e| with_start_hint(e, site))?;
    // The owners' commands move the accounts, or check this themselves.
    if !owner {
        rt.block_on(engine_db::accounts::check_place(&pools))?;
    }
    crate::life::attach(site, &cfg, &pools.site)?;
    Ok(Conn {
        rt,
        db: pools.site.clone(),
        pools,
        site: site.to_path_buf(),
    })
}

fn warn_ignored_users_url(section: Option<&toml::Table>) {
    use engine_db::config::{URL_ENV, USERS_URL_ENV, users_url_ignored};
    if users_url_ignored(section) {
        eprintln!(
            "warning: {URL_ENV} replaces both databases of site.toml, so its users_url is not \
             used: set {USERS_URL_ENV} too for a users database"
        );
    }
}

/// A connection error, with how to start the site's own PostgreSQL when it
/// has one (`compose.yml`, written by `engine new`).
fn with_start_hint(e: anyhow::Error, site: &Path) -> anyhow::Error {
    if site.join("compose.yml").is_file() {
        e.context(format!(
            "is the site's PostgreSQL running? Start it with `docker compose up -d --wait` in {}",
            site.display()
        ))
    } else {
        e
    }
}

/// A sleeping database at the start (DECISIONS.md, "Sleeping Postgres
/// watchdog"): the host's wake command and where the sleep is recorded.
pub struct AsleepStart<'a> {
    pub wake: &'a engine_db::sleep::Hook,
    pub wake_timeout: std::time::Duration,
    pub state_file: &'a Path,
    /// The engine's idle exit: while the database sleeps and nothing asks
    /// for it, the engine may exit without ever waking it.
    pub idle_exit: Option<std::time::Duration>,
}

/// Connect to the site's databases and check their migrations, waiting as long
/// as it takes while the server is unreachable (asleep, starting, down):
/// listen first, the engine serves published pages meanwhile
/// (`Starting::early`). `None` if a shutdown came first. A database that
/// answers and refuses (password, no such database) or misses migrations
/// is an error, as before.
///
/// With a sleeping database (`asleep`): if the state file says it sleeps
/// and no job is due, it is left asleep until a request needs it (or the
/// next job is due); an unreachable database is woken with the host's
/// command, at most once per `WAKE_RETRY` and only when asked for.
pub fn connect_when_reachable(
    site: &Path,
    rt: &tokio::runtime::Runtime,
    starting: &engine_core::serve::Starting,
    asleep: Option<AsleepStart<'_>>,
) -> Result<Option<Pools>> {
    let (cfg, warnings) = builder::load_config(site)?;
    for w in warnings {
        eprintln!("warning: {w}");
    }
    warn_ignored_users_url(cfg.database.as_ref());
    let dbc = Databases::from_site(cfg.database.as_ref())?.with_context(|| {
        format!(
            "this command needs the site's database: set {} or `[database] url` in site.toml",
            engine_db::config::URL_ENV
        )
    })?;
    rt.block_on(async {
        use engine_db::sleep::{WAKE_RETRY, read_state, unix_now};
        if let Some(a) = &asleep
            && let Some(st) = read_state(a.state_file).filter(|s| s.asleep)
        {
            let now = unix_now();
            if st.next_due.is_none_or(|d| d > now) {
                starting.set_asleep();
                let until_due = st
                    .next_due
                    .map(|d| std::time::Duration::from_secs((d - now) as u64));
                println!(
                    "The database is asleep (for {} s): serving published pages; a request that \
                     needs it wakes it{}",
                    now - st.since,
                    until_due
                        .map(|d| format!(", as does the next job in {} s", d.as_secs()))
                        .unwrap_or_default()
                );
                tokio::select! {
                    _ = starting.demanded() => {}
                    _ = tokio::time::sleep(until_due.unwrap_or(std::time::Duration::MAX)),
                        if until_due.is_some() => {
                        println!("A scheduled job is due: waking the database");
                    }
                    _ = engine_core::host::idle(
                        a.idle_exit.unwrap_or(std::time::Duration::MAX), None),
                        if a.idle_exit.is_some() => {
                        println!(
                            "Idle with the database asleep: exiting (socket activation starts \
                             the engine again on the next request)"
                        );
                        return Ok(None);
                    }
                    _ = starting.stopped() => return Ok(None),
                }
            }
        }
        let mut pause = std::time::Duration::from_millis(250);
        let mut waited = false;
        let mut woken_at: Option<std::time::Instant> = None;
        loop {
            let attempt = async {
                if !engine_db::pools::reachable(&dbc).await? {
                    return Ok(None);
                }
                let db = match Pools::connect(&dbc).await {
                    Ok(db) => db,
                    Err(e) if engine_db::health::is_unavailable_any(&e) => return Ok(None),
                    Err(e) => return Err(e),
                };
                crate::life::attach(site, &cfg, &db.site)?;
                let all = migrations_for(site)?;
                let pending = match db.pending(&all).await {
                    Ok(p) => p,
                    Err(e) if engine_db::health::is_unavailable_any(&e) => return Ok(None),
                    Err(e) => return Err(e),
                };
                // A feature at the edge whose own migrations are pending
                // starts off and the rest starts (`crate::compartments`);
                // the core's and the site's are still needed.
                match engine_db::accounts::check_place(&db).await {
                    Ok(()) => {}
                    Err(e) if engine_db::health::is_unavailable_any(&e) => return Ok(None),
                    Err(e) => return Err(e),
                }
                let (core, _) = crate::compartments::split_pending(&pending);
                if !core.is_empty() {
                    anyhow::bail!(
                        "the database is missing {} migration(s) ({}); run `engine migrate`",
                        core.len(),
                        core.join(", ")
                    );
                }
                Ok(Some(db))
            };
            let got = tokio::select! {
                r = attempt => r?,
                _ = starting.stopped() => return Ok(None),
            };
            if let Some(db) = got {
                // Behind PgBouncer in transaction mode, name the 1.21+ and
                // max_prepared_statements requirement when its admin
                // console says it isn't met (one connection, off the start
                // path). "Can't tell" stays quiet here; `engine doctor`
                // says it.
                if dbc.site.pooler == engine_db::config::Pooler::Transaction {
                    let dbc = dbc.clone();
                    tokio::spawn(async move {
                        for c in dbc.each() {
                            let v = engine_db::pooler::check(c).await;
                            if let engine_db::pooler::Verdict::Unmet { .. } = v {
                                eprintln!(
                                    "warning: the {} database: {}",
                                    c.target.as_str(),
                                    v.doctor_line()
                                );
                            }
                        }
                    });
                }
                // Awake: the recorded sleep is over.
                if let Some(a) = &asleep {
                    let _ = std::fs::remove_file(a.state_file);
                }
                starting.set_waiting_for_database(false);
                if waited {
                    println!("The database answers: starting.");
                }
                return Ok(Some(db));
            }
            // A sleeping database: wake it (once per WAKE_RETRY, when asked).
            if let Some(a) = &asleep
                && woken_at.is_none_or(|t| t.elapsed() >= WAKE_RETRY)
            {
                woken_at = Some(std::time::Instant::now());
                let t0 = std::time::Instant::now();
                println!("Waking the database");
                let woke = tokio::select! {
                    r = tokio::time::timeout(a.wake_timeout, async {
                        (a.wake)().await?;
                        while !engine_db::pools::reachable(&dbc).await? {
                            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        }
                        anyhow::Ok(())
                    }) => r,
                    _ = starting.stopped() => return Ok(None),
                };
                let failed = match woke {
                    Ok(Ok(())) => {
                        println!(
                            "The database is awake after {} ms",
                            t0.elapsed().as_millis()
                        );
                        continue;
                    }
                    Ok(Err(e)) => format!("wake failed: {e:#}"),
                    Err(_) => format!(
                        "wake failed: not reachable {} s after the wake command",
                        a.wake_timeout.as_secs()
                    ),
                };
                eprintln!(
                    "The database: {failed}; serving published pages and spooling form posts, \
                     trying again when a request needs it"
                );
                engine_db::sleep::note_wake_error(a.state_file, &failed);
            }
            if !waited {
                let urls: Vec<String> = dbc.each().map(|c| c.redacted_url()).collect();
                eprintln!(
                    "The database ({}) is not reachable: serving published pages, trying again",
                    urls.join(" or ")
                );
                waited = true;
            }
            starting.set_waiting_for_database(true);
            tokio::select! {
                _ = tokio::time::sleep(pause) => {}
                // Asked for again: try (and wake) at once.
                _ = starting.demanded(), if asleep.is_some() => {}
                _ = starting.stopped() => return Ok(None),
            }
            pause = (pause * 2).min(std::time::Duration::from_secs(2));
        }
    })
}

impl Conn {
    /// Fail unless every migration this binary knows is applied.
    // Used by the commands of some features only (`engine serve` checks
    // in `connect_when_reachable`).
    #[allow(dead_code)]
    pub fn ensure_migrated(&self) -> Result<()> {
        let all = migrations_for(&self.site)?;
        let pending = self.rt.block_on(self.pools.pending(&all))?;
        if !pending.is_empty() {
            anyhow::bail!(
                "the database is missing {} migration(s) ({}); run `engine migrate`",
                pending.len(),
                pending.join(", ")
            );
        }
        Ok(())
    }
}

/// `engine migrate`.
pub fn migrate_cmd(site: &Path, status_only: bool) -> Result<()> {
    let c = connect_owner(site)?;
    #[cfg(feature = "content")]
    {
        let reg = engine_content::Registry::load(site)?;
        if let Err(e) = engine_content::schema::ensure_synced(site, &reg) {
            eprintln!("warning: {e:#}");
        }
    }
    let all = migrations_for(site)?;
    if let Err(e) = c.rt.block_on(engine_db::accounts::check_place(&c.pools)) {
        // Two databases set and the accounts not moved yet: this only makes
        // empty tables. The reverse would migrate tables that are gone.
        if c.pools.split().is_none() {
            return Err(e);
        }
        eprintln!("warning: {e:#}");
    }
    if status_only {
        for s in c.rt.block_on(c.pools.status(&all))? {
            let mut notes = Vec::new();
            if s.target == migrate::Target::Users {
                notes.push("users".to_string());
            }
            if s.batched {
                notes.push("batched".to_string());
            }
            if s.reversible {
                notes.push("can roll back".to_string());
            }
            if let Some(rows) = s.progress {
                notes.push(format!("interrupted after {rows} rows: resumes"));
            }
            println!(
                "{:<8} {:<6} {}{}",
                if s.applied { "applied" } else { "pending" },
                s.kind.as_str(),
                s.id,
                if notes.is_empty() {
                    String::new()
                } else {
                    format!("  ({})", notes.join(", "))
                }
            );
        }
        return Ok(());
    }
    let ran = c.rt.block_on(c.pools.apply(&all))?;
    // With a login of its own for migrations, the request role may use
    // every table, including those just made (DECISIONS.md, "Two database
    // logins").
    for (db, app) in c.pools.each().zip(request_roles(site)?) {
        if let Some(app) = app {
            c.rt.block_on(engine_db::roles::grant(db, &app))
                .with_context(|| format!("granting the request role {app} its rows"))?;
        }
    }
    // Secrets the engine keeps in the database are made here, once, so a
    // build or a server start never has to write (and wait for a sync).
    #[cfg(feature = "forms")]
    c.rt.block_on(engine_forms::store::FormStore::new(c.db.clone()).engine_key("forms.stamp"))?;
    if ran.is_empty() {
        println!("Database is up to date ({} migrations).", all.len());
    } else {
        for id in &ran {
            println!("applied {id}");
        }
        println!("Applied {} migration(s).", ran.len());
    }
    Ok(())
}

/// `engine db`: where the accounts are (beside [`crate::fixtures`]).
#[derive(clap::Subcommand)]
pub enum AccountsCmd {
    /// Move the accounts of a site with one database into a users database
    /// of its own. Set ENGINE_DATABASE_USERS_URL and
    /// ENGINE_DATABASE_USERS_OWNER_URL for this command only, not yet for
    /// the site. Checks the logins, the free space and the migrations,
    /// pauses account changes on every node, copies, compares each table's
    /// rows and checksum, then closes the old tables. Published pages keep
    /// serving. Run it again if it was interrupted.
    Split {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Check everything and count the rows; change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Delete the accounts the users database already has (from an
        /// earlier split that was undone).
        #[arg(long)]
        replace: bool,
    },
    /// Go back to one database: open the old account tables again, as they
    /// were at the split. Every account change made since the split is lost.
    Unsplit {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Yes, lose the account changes made since the split.
        #[arg(long)]
        yes: bool,
    },
    /// Drop the old account tables a split left in the site's database.
    /// After this there is no way back but a backup.
    DropOldAccounts {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Yes, drop them for good.
        #[arg(long)]
        yes: bool,
    },
}

pub fn accounts_cmd(cmd: AccountsCmd) -> Result<()> {
    match cmd {
        AccountsCmd::Split {
            site,
            dry_run,
            replace,
        } => split_cmd(&site.site, dry_run, replace),
        AccountsCmd::Unsplit { site, yes } => unsplit_cmd(&site.site, yes),
        AccountsCmd::DropOldAccounts { site, yes } => {
            if !yes {
                anyhow::bail!(
                    "this drops the old account tables for good, and with them the way back: \
                     take a backup, then add --yes"
                );
            }
            let c = connect_owner(&site.site)?;
            let n = c.rt.block_on(engine_db::accounts::drop_old(&c.pools))?;
            println!("Dropped {n} old account table(s).");
            Ok(())
        }
    }
}

fn mib(bytes: i64) -> String {
    format!("{:.1} MiB", bytes as f64 / 1_048_576.0)
}

/// What `engine db split` checks before it changes anything: the logins,
/// and room for the copy.
async fn preflight(owners: &Pools, apps: &Databases, bytes: i64) -> Result<()> {
    let app = Pools::connect(apps)
        .await
        .context("connecting as the request logins")?;
    for ((db, owner), cfg) in app.each().zip(owners.each()).zip(apps.each()) {
        let what = cfg.target.as_str();
        let (create, schema): (bool, bool) = engine_db::query(
            "SELECT has_database_privilege(current_database(), 'CREATE'),
                    has_schema_privilege('public', 'CREATE')",
        )
        .fetch_one(owner)
        .await?;
        if !create || !schema {
            anyhow::bail!(
                "the {what} database's owner login may not create in it: use the login that owns \
                 the database (`engine migrate roles`)"
            );
        }
        for p in engine_db::roles::inspect(db).await?.problems() {
            println!("  warning: the {what} database's request login {p}");
        }
    }
    let (foreign,): (i64,) = engine_db::query(
        "SELECT count(*) FROM pg_tables WHERE schemaname = 'public'
           AND tablename LIKE 'engine\\_%' AND NOT pg_has_role(tableowner, 'USAGE')",
    )
    .fetch_one(&owners.site)
    .await?;
    if foreign > 0 {
        anyhow::bail!(
            "{foreign} of the site's tables belong to another login: set \
             ENGINE_DATABASE_OWNER_URL to the login that runs its migrations"
        );
    }
    app.close().await;
    println!("  logins      all of them connect");
    // The copy, its write-ahead log, and as much again to spare.
    let need = bytes.saturating_mul(3);
    let dir: Option<Option<String>> =
        engine_db::query("SELECT setting FROM pg_settings WHERE name = 'data_directory'")
            .fetch_optional(&owners.site)
            .await?
            .map(|(d,)| d);
    let host = owners.site.target().current_host();
    let here = ["localhost", "127.0.0.1", "::1", "/"]
        .iter()
        .any(|h| host.starts_with(h));
    let room = dir
        .flatten()
        .filter(|_| here)
        .and_then(|d| engine_core::storage::room(Path::new(&d)));
    match room {
        Some(r) if (r.headroom() as i64) < need => anyhow::bail!(
            "the copy needs {} free on the database server's disk, which has {}",
            mib(need),
            mib(r.headroom() as i64)
        ),
        Some(r) => println!(
            "  free space  {} of {} needed",
            mib(r.headroom() as i64),
            mib(need)
        ),
        None => println!(
            "  free space  can't be seen from here: the database server needs {}",
            mib(need)
        ),
    }
    Ok(())
}

fn split_cmd(site: &Path, dry_run: bool, replace: bool) -> Result<()> {
    use engine_db::accounts::{self, Phase};
    let (cfg, _) = builder::load_config(site)?;
    let section = cfg.database.as_ref();
    let apps = Databases::from_site(section)?.context("no database is configured")?;
    let Some(users) = &apps.users else {
        anyhow::bail!(
            "set {} and {} for this command: the users database to move the accounts to \
             (`engine migrate roles --users-only` prints the SQL that makes it)",
            engine_db::config::USERS_URL_ENV,
            engine_db::config::USERS_OWNER_URL_ENV
        );
    };
    let login = |c: &DbConfig| {
        engine_db::roles::url_user(&c.url).context("the database URL names no login")
    };
    let logins = (login(&apps.site)?, login(users)?);
    let c = connect_owner(site)?;
    let all = migrations_for(site)?;
    if c.rt.block_on(accounts::place(&c.db))? == accounts::Place::Site {
        println!("Checking");
        let pending = c.rt.block_on(migrate::pending(&c.db, &all))?;
        if !pending.is_empty() {
            anyhow::bail!(
                "{} migration(s) are pending ({}): run `engine migrate` without the users \
                 database's settings first",
                pending.len(),
                pending.join(", ")
            );
        }
        println!("  migrations  current");
        let plan = c.rt.block_on(accounts::plan(&c.db, &all))?;
        c.rt.block_on(preflight(&c.pools, &apps, plan.bytes()))?;
        println!("Tables to move");
        for t in &plan.tables {
            println!("  {:<32} {:>10} row(s)", t.name, t.rows);
        }
        println!(
            "  {} row(s), {} with indexes",
            plan.rows(),
            mib(plan.bytes())
        );
        if dry_run {
            println!("Dry run: nothing was changed.");
            return Ok(());
        }
    } else if dry_run {
        println!("The accounts are not in the site's database: nothing to move.");
        return Ok(());
    }
    let mut on = |p: Phase| {
        match &p {
            Phase::Preparing => println!("Making the account tables in the users database"),
            Phase::Held => println!("Account changes are paused on every node; copying"),
            Phase::Copied { table, rows } => println!("  copied {table} ({rows} rows)"),
            Phase::Verifying => println!("Comparing rows and checksums"),
            Phase::Switching => println!("Every table is the same; closing the old ones"),
            Phase::Switched => println!("The accounts are in the users database."),
        }
        #[cfg(all(feature = "fault-injection", debug_assertions))]
        if std::env::var("ENGINE_TEST_SPLIT_PAUSE").is_ok_and(|at| at == p.name()) {
            println!("paused at {}", p.name());
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
    };
    let plan = c.rt.block_on(accounts::split(
        &c.pools,
        (&logins.0, &logins.1),
        &all,
        replace,
        &mut on,
    ))?;
    if plan.tables.is_empty() {
        println!("The accounts were moved already: nothing to do.");
    }
    println!(
        "Now set {} on every node and restart them one by one. Until a node is restarted it \
         answers sign-in and the admin with a maintenance message. The old tables stay, closed, \
         until `engine db drop-old-accounts`.",
        engine_db::config::USERS_URL_ENV
    );
    Ok(())
}

fn unsplit_cmd(site: &Path, yes: bool) -> Result<()> {
    if !yes {
        anyhow::bail!(
            "going back loses every account change made since the split (new accounts, passwords, \
             passkeys, roles, tokens, sign-ins): add --yes to do it"
        );
    }
    let (cfg, _) = builder::load_config(site)?;
    let app = Databases::from_site(cfg.database.as_ref())?
        .and_then(|d| engine_db::roles::url_user(&d.site.url))
        .context("the database URL names no login")?;
    let c = connect_owner(site)?;
    let n = c.rt.block_on(engine_db::accounts::unsplit(&c.db, &app))?;
    println!(
        "{n} account table(s) are back in the site's database, as they were at the split. Unset \
         {}, run `engine migrate`, and restart every node.",
        engine_db::config::USERS_URL_ENV
    );
    Ok(())
}

/// `engine migrate rollback`.
#[derive(clap::Subcommand)]
pub enum MigrateCmd {
    /// Undo the last applied migration, or every one applied after `--to`,
    /// newest first, with their down steps (`-- migrate:down` in a SQL
    /// file, the down function of an app's data migration). Refuses, and
    /// changes nothing, when one of them has no down step; the engine's
    /// own migrations never roll back.
    Rollback {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Keep this migration (`site/0003_x` or `0003_x`) and the ones
        /// before it; undo those after it.
        #[arg(long)]
        to: Option<String>,
    },
    /// Check migration files against the expand/contract rule of rolling
    /// deploys: the previous release's nodes keep running against the new
    /// schema, so a migration may only add. Prints each statement that
    /// drops, renames, retypes or newly requires something, or that names a
    /// table of the other database (`-- migrate:target users`), and fails
    /// if there is one. A later release's contract step is marked
    /// `-- migrate:contract`. Needs no database.
    Lint {
        /// SQL migration files.
        #[arg(required = true)]
        files: Vec<std::path::PathBuf>,
    },
    /// Print the SQL a PostgreSQL superuser runs once to give a site its
    /// databases, `<name>` and `<name>_users` (accounts, used once
    /// ENGINE_DATABASE_USERS_URL is set), each with two logins: `_owner`,
    /// which owns the schema and runs migrations
    /// (ENGINE_DATABASE_OWNER_URL, ENGINE_DATABASE_USERS_OWNER_URL), and
    /// `_app`, which reads and writes rows and nothing else
    /// (ENGINE_DATABASE_URL, ENGINE_DATABASE_USERS_URL). Changes nothing.
    Roles {
        /// The site's database name (and the roles' prefix).
        #[arg(long)]
        name: String,
        /// Only the users database and its two logins, for a site that has
        /// its own database already (before `engine db split`).
        #[arg(long)]
        users_only: bool,
    },
}

/// Each database's request role, when its migrations run as another login
/// (the site's, then the users database's).
fn request_roles(site: &Path) -> Result<Vec<Option<String>>> {
    let (cfg, _) = builder::load_config(site)?;
    let section = cfg.database.as_ref();
    let (Some(apps), Some(owners)) = (
        Databases::from_site(section)?,
        Databases::owner_from_site(section)?,
    ) else {
        return Ok(Vec::new());
    };
    let user = |c: &DbConfig| engine_db::roles::url_user(&c.url);
    Ok(apps
        .each()
        .zip(owners.each())
        .map(|(app, owner)| user(app).filter(|a| Some(a) != user(owner).as_ref()))
        .collect())
}

/// `engine migrate roles`: the SQL that makes a site's databases and logins.
pub fn roles_cmd(name: &str, users_only: bool) -> Result<()> {
    let script = if users_only {
        engine_db::roles::users_setup_script(name)?
    } else {
        engine_db::roles::setup_script(name)?
    };
    print!("{script}");
    Ok(())
}

pub fn rollback_cmd(site: &Path, to: Option<String>) -> Result<()> {
    let c = connect_owner(site)?;
    let all = migrations_for(site)?;
    let undone =
        c.rt.block_on(c.pools.rollback(&all, to.as_deref(), false))?;
    for id in &undone {
        println!("rolled back {id}");
    }
    if !undone.is_empty() {
        println!(
            "Rolled back {} migration(s); `engine migrate` applies them again.",
            undone.len()
        );
    }
    Ok(())
}

/// `engine audit`.
#[derive(clap::Subcommand)]
pub enum AuditCmd {
    /// The newest entries, filtered.
    List {
        #[command(flatten)]
        site: crate::SiteArg,
        /// A content type or model.
        #[arg(long = "type")]
        object_type: Option<String>,
        /// An item's or row's id (with --type).
        #[arg(long)]
        id: Option<String>,
        /// Part of the actor's name (an email).
        #[arg(long)]
        actor: Option<String>,
        /// create, update, delete, publish, unpublish.
        #[arg(long)]
        action: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: i64,
        /// Print JSON lines.
        #[arg(long)]
        json: bool,
    },
    /// Write entries for a log collector, oldest first: JSON Lines or CEF.
    Export(crate::audit_export::ExportArgs),
    /// Remove entries older than `[audit] retention_days` (default 365;
    /// 0 keeps everything). With `[audit.export]`, entries not yet sent are
    /// held for hold_days more.
    Prune {
        #[command(flatten)]
        site: crate::SiteArg,
    },
}

pub fn audit_cmd(cmd: AuditCmd) -> Result<()> {
    match cmd {
        AuditCmd::List {
            site,
            object_type,
            id,
            actor,
            action,
            limit,
            json,
        } => {
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            let f = engine_lifecycle::audit::Filter {
                object_type,
                object_id: id,
                actor,
                action,
                ..Default::default()
            };
            let (rows, total) =
                c.rt.block_on(engine_lifecycle::audit::list(&c.db, &f, limit, 0))?;
            for e in &rows {
                if json {
                    println!("{}", serde_json::to_string(e)?);
                } else {
                    let fields: Vec<&String> = e
                        .changes
                        .as_object()
                        .map(|m| m.keys().collect())
                        .unwrap_or_default();
                    println!(
                        "{:>6}  {}  {:<7} {:<9} {}#{}  by {} {}{}",
                        e.id,
                        e.at,
                        e.actor_kind,
                        e.action,
                        e.object_type,
                        e.object_id,
                        e.actor.as_deref().unwrap_or("-"),
                        if fields.is_empty() {
                            String::new()
                        } else {
                            format!(
                                " [{}]",
                                fields
                                    .iter()
                                    .map(|s| s.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        },
                        e.note
                            .as_deref()
                            .map(|n| format!(" ({n})"))
                            .unwrap_or_default()
                    );
                }
            }
            if !json {
                println!("({} of {total} entries)", rows.len());
            }
        }
        AuditCmd::Export(args) => crate::audit_export::export_cmd(args)?,
        AuditCmd::Prune { site } => {
            let (cfg, _) = builder::load_config(&site.site)?;
            let audit = crate::life::audit_config(&cfg)?;
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            let n =
                c.rt.block_on(engine_lifecycle::audit::prune(&c.db, &audit))?;
            if audit.retention_days == 0 {
                println!("[audit] retention_days = 0: entries are kept forever.");
            } else {
                println!(
                    "Removed {} entries older than {} days.",
                    n.removed, audit.retention_days
                );
                if let Some(w) = n.warning() {
                    engine_core::log::error(&w);
                }
            }
        }
    }
    Ok(())
}

/// `engine migrate lint`.
pub fn lint_cmd(files: &[std::path::PathBuf]) -> anyhow::Result<()> {
    let mut found = 0;
    // The tables of the engine and the site crate, then the files': what a
    // file may name depends on the database each was made in.
    let mut all = embedded_migrations();
    let known = all.len();
    for f in files {
        let text = std::fs::read_to_string(f)
            .map_err(|e| anyhow::anyhow!("reading {}: {e}", f.display()))?;
        for x in engine_db::migrate::lint(&text) {
            println!("{}: {}: {}", f.display(), x.why, x.statement);
            found += 1;
        }
        all.push(Migration::parse(f.display().to_string(), &text)?);
    }
    let mut across = 0;
    for (id, x) in migrate::lint_targets(&all) {
        // The embedded ones are checked by the engine's own tests.
        if all[known..].iter().any(|m| m.id == id) {
            println!("{id}: {}: {}", x.why, x.statement);
            across += 1;
        }
    }
    if found > 0 {
        anyhow::bail!(
            "{found} statement(s) an older binary could not run against: expand now and \
             contract in a later release (`-- migrate:contract`); see docs/scale-out"
        );
    }
    if across > 0 {
        anyhow::bail!(
            "{across} statement(s) across the site's and the users database: they fail on a \
             site with [database] users_url; see docs/databases"
        );
    }
    println!("{} file(s): additive only", files.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A migration embedded in the binary names no table of the other
    /// database: it would fail on a site with `users_url`.
    #[test]
    fn embedded_migrations_stay_in_their_database() {
        let found = migrate::lint_targets(&embedded_migrations());
        assert!(found.is_empty(), "{found:#?}");
    }

    /// What the site's database has of accounts after every embedded
    /// migration: foreign keys to an account table, those tables
    /// themselves, and the `engine_user_ref` comments.
    #[cfg(all(feature = "workflow", feature = "payments", feature = "organisations"))]
    async fn account_traces(db: &Db) -> [Vec<String>; 3] {
        let mut out = [const { Vec::new() }; 3];
        for (sql, list) in [
            "SELECT format('%s %s', conrelid::regclass, conname) FROM pg_constraint
             WHERE contype = 'f' AND conrelid::regclass::text = ANY ($1)
               AND confrelid::regclass::text
                   IN ('engine_users', 'engine_roles', 'engine_organisations')
             ORDER BY 1",
            "SELECT relname::text FROM pg_class
             WHERE relname IN ('engine_users', 'engine_roles', 'engine_organisations')
               AND $1::text[] IS NOT NULL ORDER BY 1",
            "SELECT format('%s.%s: %s', c.oid::regclass, a.attname, d.description)
             FROM pg_description d
             JOIN pg_class c ON c.oid = d.objoid AND d.classoid = 'pg_class'::regclass
             JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = d.objsubid
             WHERE d.description LIKE 'engine\\_users: %' AND $1::text[] IS NOT NULL
             ORDER BY 1",
        ]
        .into_iter()
        .zip(&mut out)
        {
            let tables: Vec<String> = ACCOUNT_REF_TABLES.iter().map(|t| t.to_string()).collect();
            let rows: Vec<(String,)> = engine_db::query(sql)
                .bind(tables)
                .fetch_all(db)
                .await
                .unwrap();
            *list = rows.into_iter().map(|(x,)| x).collect();
        }
        out
    }

    /// The tables the nine marked migrations give a key to an account table.
    #[cfg(all(feature = "workflow", feature = "payments", feature = "organisations"))]
    const ACCOUNT_REF_TABLES: [&str; 13] = [
        "engine_workflow",
        "engine_workflow_log",
        "engine_workflow_step",
        "engine_workflow_approval",
        "engine_workflow_comment",
        "engine_releases",
        "engine_release_items",
        "engine_item_unpublish",
        "engine_object_grants",
        "engine_cart_lines",
        "engine_orders",
        "engine_donations",
        "engine_subscriptions",
    ];

    /// The shipped migrations with foreign keys to accounts end the same on
    /// either kind of site: no such key, and the same declarations.
    #[cfg(all(feature = "workflow", feature = "payments", feature = "organisations"))]
    #[tokio::test(flavor = "multi_thread")]
    async fn no_account_key_is_left_with_one_database_or_two() {
        use engine_db::testing::{SplitDb, TestDb};
        let all = embedded_migrations();
        let marked: Vec<&str> = all
            .iter()
            .filter(|m| m.account_refs)
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(marked.len(), 9, "only the shipped ones: {marked:?}");
        let Some(one) = TestDb::create("no_account_key_is_left (one)").await else {
            return;
        };
        Pools::one(one.db.clone()).apply(&all).await.unwrap();
        let [keys, tables, one_refs] = account_traces(&one.db).await;
        assert!(keys.is_empty(), "one database: {keys:?}");
        assert_eq!(tables.len(), 3, "the real ones: {tables:?}");
        one.cleanup().await;

        let two = SplitDb::create("no_account_key_is_left (two)")
            .await
            .expect("a test database, as above");
        two.migrate(&all).await.unwrap();
        let [keys, tables, two_refs] = account_traces(&two.owners.site).await;
        assert!(keys.is_empty(), "two databases: {keys:?}");
        assert!(tables.is_empty(), "stand-ins left: {tables:?}");
        two.cleanup().await;

        assert!(one_refs.len() >= 15, "{one_refs:?}");
        assert_eq!(one_refs, two_refs);
    }
}
