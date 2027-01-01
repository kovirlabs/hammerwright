//! `engine doctor`: the limits this engine sizes from the machine, each
//! with the formula and whether the site's configuration set it.

use std::path::Path;

use anyhow::{Result, bail};
use engine_core::limits::{self, Limits, LimitsConfig, SectionOverrides, Source};
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
use engine_db::migrate::Target;

pub fn run(site: &Path) -> Result<()> {
    #[allow(unused_variables)]
    let (loaded, cdn, hooks, i18n, mail, residency) = if site.join("site.toml").is_file() {
        let (cfg, _) = engine_core::builder::load_config(site)?;
        let mail = cfg.mail.clone();
        let i18n = engine_core::i18n::I18n::for_site(&cfg, Some(site));
        let residency = residency_report(&cfg, |v| std::env::var(v).ok());
        (
            Some(cfg.site.name),
            Some(cfg.cache.cdn),
            Some(cfg.webhooks),
            Some(i18n),
            mail,
            residency,
        )
    } else {
        (None, None, None, None, None, None)
    };
    let (cfg, sections) = limits::overrides();
    let (cpus, memory) = engine_core::resources::describe();
    print!(
        "{}",
        report(
            &cpus,
            &memory,
            loaded.as_deref(),
            limits::current(),
            &cfg,
            &sections
        )
    );
    print!("{}", crate::hostcmd::doctor_report());
    print!("{}", crate::hostcmd::storage_report(site));
    if let Some(hooks) = hooks.as_ref().filter(|h| !h.is_empty()) {
        print!("{}", webhooks_report(hooks));
    }
    if let Some(cdn) = &cdn {
        print!("{}", cdn_report(cdn));
    }
    #[cfg(feature = "db-postgres")]
    if loaded.is_some() {
        let (cfg, _) = engine_core::builder::load_config(site)?;
        print!("{}", crate::backup::doctor_report(site, &cfg));
    }
    if loaded.is_some() {
        print!("{}", database(site));
        print!("{}", audit_export(site));
        print!("{}", compartments(site));
    }
    // The sending domain's SPF, DKIM and DMARC records.
    #[cfg(feature = "mail")]
    if mail.is_some() {
        print!("{}", crate::mail::doctor_report(site, mail.as_ref()));
    }
    if let Some(i) = &i18n {
        print!("{}", i18n_report(i));
    }
    #[cfg(feature = "admin")]
    print!(
        "{}",
        crate::control::capsule::privilege::doctor_report(std::path::Path::new(
            crate::control::capsule::DEFAULT_STATE
        ))
    );
    if let Some((text, failed)) = residency {
        print!("{text}");
        if failed > 0 {
            bail!("[residency]: {failed} place(s) outside the allowed regions or not stated");
        }
    }
    Ok(())
}

/// `[residency]`: each place data goes to with the region the operator
/// stated, and how many of them fail. `None` without the section. Reads
/// the configuration only, so a place counts as used even if this build
/// lacks its feature. `env`: the environment's variables.
fn residency_report(
    cfg: &engine_core::config::SiteConfig,
    env: impl Fn(&str) -> Option<String>,
) -> Option<(String, usize)> {
    use engine_core::residency::{PLACES, Verdict, check};
    let r = cfg.residency.as_ref()?;
    let set = |v: &str| env(v).is_some_and(|x| !x.trim().is_empty());
    let has = |t: &Option<toml::Table>, k: &str| t.as_ref().is_some_and(|t| t.contains_key(k));
    let used = |place: &str| match place {
        "site_database" => set("ENGINE_DATABASE_URL") || has(&cfg.database, "url"),
        // As engine_db::config reads it: the section's belongs to its `url`.
        "users_database" => {
            set("ENGINE_DATABASE_USERS_URL")
                || (has(&cfg.database, "users_url") && !set("ENGINE_DATABASE_URL"))
        }
        "bucket" => cfg
            .publish
            .as_ref()
            .and_then(|t| t.get("target")?.as_str())
            .is_some_and(|t| t == "s3"),
        "backup" => cfg.backup.is_some(),
        "mail" => set("ENGINE_SMTP_URL") || has(&cfg.mail, "smtp_url"),
        "key_service" => has(&cfg.auth, "key_service"),
        "audit_export" => has(&cfg.audit, "export"),
        _ => true,
    };
    let mut out = format!(
        "\nData residency ([residency]; as the operator declared it, which the engine can't verify)\n  \
         allowed: {}\n",
        r.allowed.join(", ")
    );
    let mut failed = 0;
    for (place, region, verdict) in check(r, used) {
        let what = PLACES.iter().find(|p| p.0 == place).map_or("", |p| p.1);
        let says = match verdict {
            Verdict::Allowed => "ok",
            Verdict::Outside => "FAIL: not an allowed region",
            Verdict::NotStated => "FAIL: in use, no region stated",
            Verdict::NotUsed => "not used",
        };
        failed += usize::from(verdict.fails());
        out.push_str(&format!(
            "  {place:<15} {:<15} {says} ({what})\n",
            region.as_deref().unwrap_or("-")
        ));
    }
    Some((out, failed))
}

/// The site's languages and their catalogues: how each language's URLs
/// are made, problems found reading the catalogues (each message that
/// does not parse, with its file and line), and the messages each
/// language lacks (shown in the default language instead).
pub(crate) fn i18n_report(i: &engine_core::i18n::I18n) -> String {
    use engine_core::i18n::{data, plural};
    let l = &i.locales;
    let mut out = String::from("\nLanguages (DECISIONS.md, \"Internationalisation\")\n");
    let (zone, _) = l.time_zone();
    out.push_str(&format!(
        "  default {}, time zone {zone}{}\n",
        l.default().tag,
        if l.is_multilingual() {
            ""
        } else {
            " (one language: no prefixes, no hreflang)"
        }
    ));
    // Where each language looks for an item it has no translation of.
    if l.is_multilingual() {
        out.push_str(&format!(
            "  fallbacks ({}):\n",
            if l.fallback_pages() {
                "a missing translation shows the fallback's content, fallback_pages = true"
            } else {
                "a missing translation is 404, fallback_pages = false"
            }
        ));
        for x in l.list().iter().filter(|x| !x.tag.eq(&l.default().tag)) {
            let chain: Vec<&str> = l.fallback_chain(&x.tag).iter().map(AsRef::as_ref).collect();
            out.push_str(&format!("    {} → {}\n", x.tag, chain.join(" → ")));
        }
    }
    // Every language the site has, and the engine's own languages its
    // pages may be shown in.
    let mut tags: Vec<String> = l.list().iter().map(|x| x.tag.to_string()).collect();
    for t in i.available() {
        if !tags.contains(&t) {
            tags.push(t);
        }
    }
    for tag in &tags {
        let site_lang = l.get(tag);
        let at = match site_lang {
            Some(x) => match (&x.domain, x.prefix.as_str()) {
                (Some(d), _) => format!("at {d}/"),
                (None, "") => "at /".to_string(),
                (None, p) => format!("at {p}/"),
            },
            None => "the engine's pages only".to_string(),
        };
        let mut notes = Vec::new();
        if data::find(tag).is_none() {
            notes.push("no date and number data: English formats");
        }
        if plural::known(tag).is_none() {
            notes.push("no plural rules: English's");
        }
        if engine_core::i18n::MACHINE_DRAFTED.contains(&tag.as_str()) {
            notes.push("the engine's catalogue is a machine-drafted first pass: needs review");
        }
        let missing = if *tag == *l.default().tag {
            Vec::new()
        } else {
            i.missing(tag)
        };
        out.push_str(&format!(
            "  {tag:<8} {at}; {} message(s) missing{}{}\n",
            missing.len(),
            if notes.is_empty() { "" } else { "; " },
            notes.join("; ")
        ));
        for m in missing.iter().take(12) {
            out.push_str(&format!("             missing: {m}\n"));
        }
        if missing.len() > 12 {
            out.push_str(&format!(
                "             ... and {} more (shown in {})\n",
                missing.len() - 12,
                l.default().tag
            ));
        }
    }
    let problems = i.problems();
    if problems.is_empty() {
        out.push_str("  catalogues: no problems\n");
    } else {
        for p in problems {
            out.push_str(&format!("  problem: {p}\n"));
        }
    }
    out
}

/// A webhook URL for printing: scheme, host and path only. Some webhooks
/// carry their secret in the query string, so it is never shown.
pub(crate) fn redact_url(url: &str) -> String {
    let (base, hidden) = match url.find(['?', '#']) {
        Some(i) => (&url[..i], true),
        None => (url, false),
    };
    if hidden {
        format!("{base}?… (query hidden)")
    } else {
        base.to_string()
    }
}

/// `[[webhooks]]`: where events go (URLs without their query string) and
/// whether each signing secret is set (never its value).
fn webhooks_report(tables: &[toml::Table]) -> String {
    let mut out = String::from("\nOutbound webhooks ([[webhooks]])\n");
    for (i, t) in tables.iter().enumerate() {
        let get = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let name = Some(get("name"))
            .filter(|n| !n.is_empty())
            .map(str::to_string);
        let name = name.unwrap_or_else(|| format!("#{}", i + 1));
        let secret = match get("secret_env") {
            "" => "no secret_env (misconfigured)".to_string(),
            v if std::env::var_os(v).is_some_and(|x| !x.is_empty()) => {
                format!("secret from {v} (set)")
            }
            v => format!("secret from {v} (NOT SET: deliveries will fail)"),
        };
        let events: Vec<&str> = t
            .get("events")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|e| e.as_str()).collect())
            .unwrap_or_else(|| vec!["*"]);
        out.push_str(&format!(
            "  {name:<16} POST {} for {} ({secret}){}\n",
            redact_url(get("url")),
            events.join(", "),
            if cfg!(feature = "jobs") {
                ""
            } else {
                " (NOT IN THIS BUILD: it needs the `jobs` feature)"
            }
        ));
    }
    out
}

/// `[cache.cdn]`: what shared caches are told, and how they are purged.
fn cdn_report(c: &engine_core::cdn::CdnConfig) -> String {
    use engine_core::cdn::PurgeKind;
    let mut out = String::from(
        "
CDN ([cache.cdn])
",
    );
    if !c.enabled {
        out.push_str(
            "  off: no surrogate keys; shared HTML is `no-cache` with an ETag, like for \
             browsers
",
        );
        return out;
    }
    out.push_str(&format!(
        "  surrogate keys   Cache-Tag and Surrogate-Key on shared pages{}; published pages \
         from their markers in {}/ (Caddy: HAMMERWRIGHT_CDN=on)
",
        if c.key_prefix.is_empty() {
            String::new()
        } else {
            format!(", prefixed `{}`", c.key_prefix)
        },
        engine_core::cdn::KEYS_DIR
    ));
    out.push_str(&format!(
        "  shared caches    CDN-Cache-Control and Surrogate-Control: {} (browsers: no-cache)\n",
        c.shared_cache_control()
    ));
    let purge = match (c.purge, c.webhook()) {
        (PurgeKind::None, _) => {
            "none: CDN copies expire after shared_max_age (the fallback)".to_string()
        }
        (PurgeKind::Webhook, Ok(Some(w))) => {
            let token = match &w.token_env {
                None => "no token".to_string(),
                Some(v) if std::env::var_os(v).is_some() => format!("token from {v} (set)"),
                Some(v) => format!("token from {v} (NOT SET: purges will fail)"),
            };
            format!(
                "webhook {} {} ({token}); {} keys per request, one request per {} ms, \
                 through the job queue{}",
                w.method,
                redact_url(&w.url),
                w.max_keys,
                w.interval_ms,
                if cfg!(feature = "jobs") {
                    ""
                } else {
                    " (NOT IN THIS BUILD: it needs the `jobs` feature)"
                }
            )
        }
        (PurgeKind::Webhook, _) => "webhook (misconfigured)".to_string(),
    };
    out.push_str(&format!("  purge by tag     {purge}\n"));
    out
}

/// Whether the site's database answers now, and what waits in the form
/// spool.
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn database(site: &Path) -> String {
    let mut out = String::from("\nDatabase\n");
    match crate::db::databases(site) {
        Ok(None) => out.push_str("  none configured\n"),
        Err(e) => out.push_str(&format!("  configuration: {e:#}\n")),
        Ok(Some(all)) => {
            if all.users.is_some() {
                let n: Vec<String> = all.each().map(|c| c.max_connections.to_string()).collect();
                out.push_str(&format!(
                    "  two databases: the site's and the users' (connections: {})\n",
                    n.join(" + ")
                ));
            }
            for cfg in all.each() {
                if cfg.target == Target::Users {
                    out.push_str("\nUsers database\n");
                }
                out.push_str(&one_database(site, cfg, all.users.is_some()));
            }
            // Of the last one reported: where the accounts are.
            #[cfg(feature = "auth")]
            out.push_str(&crate::keys::doctor_report(site));
        }
    }
    if site.join("migrations/sqlite").is_dir() {
        out.push_str(
            "  note        migrations/sqlite/ is no longer used (SQLite was removed in 0.8; \
             PostgreSQL is the only database): delete it\n",
        );
    }
    out.push_str(&sleep_report(site));
    #[cfg(feature = "realtime")]
    out.push_str(&live_report(limits::current().live_subscribers));
    let dir = std::env::var_os("ENGINE_FORM_SPOOL_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| site.join(".engine/spool/forms"));
    let (n, bytes) = std::fs::read_dir(&dir)
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
                .fold((0u64, 0u64), |(n, b), e| {
                    (n + 1, b + e.metadata().map(|m| m.len()).unwrap_or(0))
                })
        })
        .unwrap_or((0, 0));
    out.push_str(&format!(
        "  form spool  {n} post(s), {bytes} bytes waiting in {}\n",
        dir.display()
    ));
    let q = dir.join("quarantine");
    let set_aside = std::fs::read_dir(&q)
        .map(|d| d.flatten().count())
        .unwrap_or(0);
    if set_aside > 0 {
        out.push_str(&format!(
            "  form spool  {set_aside} post(s) the database refused, set aside in {} (look at \
             them, then delete them)\n",
            q.display()
        ));
    }
    out
}

/// Where the accounts are, when there is something to do about it (`split`:
/// a users database is set).
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
async fn accounts_note(db: &engine_db::Db, split: bool) -> Option<&'static str> {
    use engine_db::accounts::{Place, old_tables, place};
    match (split, place(db).await.ok()?) {
        (false, Place::Site) => Some(
            "  accounts    in the site's own database, which its login can read. `engine db split` \
             moves them to a users database (docs: \"Move accounts to a users database\")\n",
        ),
        (true, Place::Site) => Some(
            "  accounts    STILL IN THE SITE'S DATABASE although users_url is set: the engine \
             won't start until `engine db split` has moved them\n",
        ),
        (split, Place::Elsewhere) if old_tables(db).await.ok()? => Some(if split {
            "  accounts    moved; the old tables are still here, closed. When you no longer need \
             the way back: `engine db drop-old-accounts`\n"
        } else {
            "  accounts    MOVED to a users database, but users_url is not set: set it, or go \
             back with `engine db unsplit`\n"
        }),
        _ => None,
    }
}

/// One of the site's databases: whether it answers now, and as whom.
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn one_database(site: &Path, cfg: &engine_db::DbConfig, split: bool) -> String {
    let mut out = String::new();
    let started = std::time::Instant::now();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let r = rt.map_err(anyhow::Error::from).and_then(|rt| {
        rt.block_on(async {
            let db = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                engine_db::Db::connect(cfg),
            )
            .await
            .map_err(|_| anyhow::anyhow!("no answer within 5 s"))??;
            let ms = started.elapsed().as_millis();
            let rights = engine_db::roles::inspect(&db).await;
            // The publish lock is in the site's own database.
            let lead = match cfg.target {
                Target::Site | Target::Both => {
                    Some(engine_db::leader::holder(&db, engine_db::leader::PUBLISH_KEY).await)
                }
                Target::Users => None,
            };
            let accounts = match cfg.target {
                Target::Users => None,
                Target::Site | Target::Both => accounts_note(&db, split).await,
            };
            let primary = db.target().current_host();
            let replicas = db.replicas().status();
            db.close().await;
            let pgbouncer = match cfg.pooler {
                engine_db::config::Pooler::Transaction => Some(engine_db::pooler::check(cfg).await),
                engine_db::config::Pooler::Session => None,
            };
            anyhow::Ok((ms, rights, lead, accounts, primary, (replicas, pgbouncer)))
        })
    });
    match r {
        Ok((ms, rights, lead, accounts, primary, (replicas, pgbouncer))) => {
            out.push_str(&format!(
                "  {}  reachable (connected in {ms} ms)\n",
                cfg.redacted_url(),
            ));
            out.push_str(&resilience_report(
                cfg,
                &primary,
                &replicas,
                pgbouncer.as_ref(),
            ));
            out.push_str(&roles_report(
                &rights,
                owner_url_set(site, cfg.target),
                cfg.target,
            ));
            if let Some(lead) = &lead {
                out.push_str(&nodes_report(lead));
            }
            out.push_str(accounts.unwrap_or(""));
        }
        Err(e) => out.push_str(&format!(
            "  {}  UNREACHABLE: {e:#}\n  published pages are still served; pages \
             rendered per request answer 503 and form posts wait in the spool\n",
            cfg.redacted_url()
        )),
    }
    out
}

/// The variable and the `[database]` key of a database's owner login.
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn owner_setting(target: Target) -> (&'static str, &'static str) {
    use engine_db::config::{OWNER_URL_ENV, USERS_OWNER_URL_ENV};
    match target {
        Target::Site | Target::Both => (OWNER_URL_ENV, "owner_url"),
        Target::Users => (USERS_OWNER_URL_ENV, "users_owner_url"),
    }
}

/// Whether migrations have a login of their own.
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn owner_url_set(site: &Path, target: Target) -> bool {
    let (var, key) = owner_setting(target);
    std::env::var(var).is_ok_and(|v| !v.trim().is_empty())
        || engine_core::builder::load_config(site)
            .ok()
            .and_then(|(c, _)| c.database)
            .is_some_and(|d| d.contains_key(key))
}

/// Several engine processes on this database (DECISIONS.md, "Several
/// engine nodes on one database"): which one publishes, and the checks a
/// load balancer should use.
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn nodes_report(lead: &anyhow::Result<(Option<String>, i64)>) -> String {
    let mut out = String::new();
    match lead {
        Ok((who, engines)) => {
            out.push_str(&format!("  engine processes connected: {engines}\n"));
            match who {
                Some(w) => out.push_str(&format!("  publish lock: held by {w}\n")),
                None if *engines > 0 => out.push_str(
                    "  publish lock: not held (nobody publishes; is a publishing build serving?)\n",
                ),
                None => out.push_str("  publish lock: not held\n"),
            }
        }
        Err(e) => out.push_str(&format!("  publish lock: cannot tell: {e:#}\n")),
    }
    let drain = engine_core::host::drain_period();
    out.push_str(&format!(
        "  load balancer: liveness GET /_engine/alive, readiness GET /_engine/ready; \
         drain on stop {} s ({})\n",
        drain.as_secs(),
        engine_core::host::DRAIN_ENV
    ));
    out
}

/// Failover, replicas and the pooler (DECISIONS.md, "Database
/// resilience"): the primary in use when the URL lists several hosts,
/// each replica's lag, `pooler` not matching the URLs, and whether the
/// PgBouncer meets transaction mode's needs (`engine_db::pooler`).
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn resilience_report(
    cfg: &engine_db::DbConfig,
    primary: &str,
    replicas: &[engine_db::failover::ReplicaStatus],
    pgbouncer: Option<&engine_db::pooler::Verdict>,
) -> String {
    let mut out = String::new();
    if cfg.candidates().is_ok_and(|(c, rw)| c.len() > 1 || rw) {
        out.push_str(&format!("  primary: {primary} (followed on failover)\n"));
    }
    for r in replicas {
        out.push_str(&match (r.usable, r.lag) {
            (true, Some(l)) => format!(
                "  replica {}: serves signed-out page reads (lag {:.1} s)\n",
                r.name,
                l.as_secs_f64()
            ),
            (false, Some(l)) => format!(
                "  replica {}: LEFT OUT, {:.1} s behind (limit {:.1} s)\n",
                r.name,
                l.as_secs_f64(),
                cfg.replica_max_lag.as_secs_f64()
            ),
            (_, None) => format!("  replica {}: LEFT OUT, doesn't answer\n", r.name),
        });
    }
    if cfg.pooler == engine_db::config::Pooler::Transaction {
        out.push_str("  pooler: transaction mode (LISTEN and the publish lock use direct_url)\n");
    }
    if let Some(v) = pgbouncer {
        out.push_str(&format!("  {}\n", v.doctor_line()));
    }
    for w in cfg.pooler_warnings() {
        out.push_str(&format!("  warning: {w}\n"));
    }
    out
}

/// The two logins (DECISIONS.md, "Two database logins"): what the request
/// role may do, and whether migrations run as an owner of their own.
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn roles_report(
    rights: &anyhow::Result<engine_db::roles::Rights>,
    owner_set: bool,
    target: Target,
) -> String {
    let (var, key) = owner_setting(target);
    let mut out = String::new();
    match rights {
        Err(e) => out.push_str(&format!("  roles       could not read them: {e:#}\n")),
        Ok(r) => {
            let problems = r.problems();
            if problems.is_empty() {
                out.push_str(&format!(
                    "  request role {}: rows only (no CREATE, DROP, ALTER; not a superuser)\n",
                    r.role
                ));
            } else {
                out.push_str(&format!("  request role {}: MORE THAN ROWS\n", r.role));
                for p in problems {
                    out.push_str(&format!("    - {p}\n"));
                }
            }
        }
    }
    out.push_str(&if owner_set {
        format!("  owner role  migrations use {var} (or [database] {key})\n")
    } else {
        "  owner role  not set: migrations use the request login (one login for both; \
         `engine migrate roles --name <site>` prints the SQL for two)\n"
            .to_string()
    });
    out
}

/// The sleeping database: the hosting admin's setting and the last state
/// the engine recorded (read from files: `doctor` never wakes it).
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn sleep_report(site: &Path) -> String {
    let set = match engine_core::host::db_sleep() {
        Ok(None) => return "  sleep       off (the hosting admin's db_sleep_seconds)\n".into(),
        Ok(Some(s)) => s,
        Err(e) => return format!("  sleep       host settings: {e:#}\n"),
    };
    let mut out = format!(
        "  sleep       after {} s unused; wake: {}; sleep: {}\n",
        set.idle.as_secs(),
        set.wake.join(" "),
        set.sleep.join(" ")
    );
    let now = engine_db::sleep::unix_now();
    match engine_db::sleep::read_state(&site.join(".engine/db-sleep.json")) {
        Some(st) if st.asleep => {
            out.push_str(&format!("  sleep       asleep for {} s", now - st.since));
            if let Some(d) = st.next_due {
                out.push_str(&format!("; next job due in {} s", d - now));
            }
            out.push('\n');
            if let Some(e) = st.last_wake_error {
                out.push_str(&format!("  sleep       LAST WAKE FAILED: {e}\n"));
            }
        }
        _ => out.push_str("  sleep       awake (or never put to sleep)\n"),
    }
    out
}

/// Live regions: the endpoint's limits and what keeps the site awake.
#[cfg(feature = "realtime")]
fn live_report(limit: usize) -> String {
    let awake = match engine_core::host::live_keeps_awake() {
        Ok(true) => "yes".to_string(),
        Ok(false) => "no".to_string(),
        Err(e) => format!("host settings: {e:#}"),
    };
    let mut out = format!(
        "  live        streams at {} (at most {limit} at once, see Limits); open streams keep \
         the site awake: {awake} (the hosting admin's live_keeps_awake)\n",
        engine_realtime::PATH
    );
    if let Some((_, hard)) = engine_core::resources::open_files() {
        let want = limit as u64 + 256;
        if hard < want {
            out.push_str(&format!(
                "  live        OPEN-FILE LIMIT {hard} (hard) is below the subscriber limit plus \
                 room for requests ({want}): raise LimitNOFILE= or set [limits] \
                 live_subscribers\n"
            ));
        } else {
            out.push_str(&format!(
                "  live        open-file limit {hard} (the engine raises its soft limit to it)\n"
            ));
        }
    }
    out
}

#[cfg(not(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
)))]
fn database(_site: &Path) -> String {
    String::new()
}

/// `[audit.export]`: where the audit log goes, its lag and last error.
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn audit_export(site: &Path) -> String {
    crate::audit_export::doctor_report(site)
}

#[cfg(not(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
)))]
fn audit_export(_site: &Path) -> String {
    String::new()
}

/// Each compartment's priority, shares and deadline, and the states the
/// running server last recorded (`.engine/compartments.json`).
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn compartments(site: &Path) -> String {
    let pool = match crate::db::db_config(site) {
        Ok(Some(c)) => c.max_connections,
        _ => limits::current().db_connections,
    };
    crate::compartments::doctor_report(site, pool)
}

#[cfg(not(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
)))]
fn compartments(_site: &Path) -> String {
    String::new()
}

fn report(
    cpus: &str,
    memory: &str,
    site: Option<&str>,
    l: Limits,
    cfg: &LimitsConfig,
    sections: &SectionOverrides,
) -> String {
    let mut out = format!(
        "engine doctor (preset {})\n\nDetected\n  CPUs    {cpus}\n  memory  {memory}\n",
        engine_core::features::PRESET
    );
    out.push_str(&match site {
        Some(name) => format!("  site    {name} (its [limits] and other overrides applied)\n"),
        None => "  site    none here (no site.toml): the values without overrides\n".into(),
    });
    out.push_str("\nLimits (no separate small mode: the same formulas on every machine)\n");
    for e in l.explain(cfg, sections) {
        let why = match e.source {
            Source::Auto => format!("auto: {}", e.formula),
            Source::Configured(key) => format!("set by {key} (auto would be: {})", e.formula),
        };
        out.push_str(&format!("  {:<54} {:>12}   {why}\n", e.name, e.value));
    }
    let (arenas, why) = engine_core::memory::describe(8 * engine_core::resources::get().cpus);
    out.push_str(&format!(
        "  {:<54} {arenas:>12}   {why}\n",
        "allocator arenas"
    ));
    out.push_str(
        "\nBackground work (image variants, compressing a bulk publish) runs at nice \
         10, so serving comes first.\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::resources::Resources;

    fn residency(extra: &str, env: &[(&str, &str)]) -> Option<(String, usize)> {
        let text = format!(
            "[site]\nname = \"R\"\nbase_url = \"https://r.example\"\n\
             [database]\nurl = \"postgres://localhost/r\"\n\
             [backup]\ntarget = \"s3\"\n{extra}"
        );
        let cfg: engine_core::config::SiteConfig = toml::from_str(&text).unwrap();
        residency_report(&cfg, |k| {
            env.iter().find(|e| e.0 == k).map(|e| e.1.to_string())
        })
    }

    #[test]
    fn residency_passes_and_fails() {
        assert_eq!(residency("", &[]), None);
        let ok = "[residency]\nallowed = [\"eu-1\", \"eu-2\"]\n\
                  [residency.places]\nsite_database = \"eu-1\"\nbackup = \"EU-2\"\n";
        let (text, failed) = residency(ok, &[]).unwrap();
        assert_eq!(failed, 0, "{text}");
        for (place, _) in engine_core::residency::PLACES {
            assert!(text.contains(place), "{place} in {text}");
        }
        // The environment adds a mail relay and a second database.
        let env = [
            ("ENGINE_SMTP_URL", "smtp://u:secret@relay.example"),
            ("ENGINE_DATABASE_USERS_URL", "postgres://x"),
        ];
        let (text, failed) = residency(ok, &env).unwrap();
        assert_eq!(failed, 2, "{text}");
        assert!(
            text.contains("no region stated") && !text.contains("secret"),
            "{text}"
        );
        // One outside, whether it is used yet or not.
        for place in ["backup", "audit_export"] {
            let bad = ok.replace("backup = \"EU-2\"\n", "");
            let bad = format!("{bad}{place} = \"us-1\"\n");
            let (text, _) = residency(&bad, &[]).unwrap();
            assert!(text.contains("us-1            FAIL"), "{text}");
        }
    }

    #[cfg(any(
        feature = "content",
        feature = "auth",
        feature = "forms",
        feature = "jobs",
        feature = "media",
        feature = "realtime"
    ))]
    #[test]
    fn doctor_names_the_pgbouncer_requirement() {
        use engine_db::pooler::{Verdict, judge};
        let mut cfg = engine_db::DbConfig::new("postgres://engine@pgbouncer:6432/site");
        cfg.pooler = engine_db::config::Pooler::Transaction;
        cfg.direct_url = Some("postgres://engine@db:5432/site".into());
        let old = judge("PgBouncer 1.18.0", &[]);
        let text = resilience_report(&cfg, "db", &[], Some(&old));
        assert!(text.contains("pooler: transaction mode"), "{text}");
        assert!(
            text.contains("NOT MET: PgBouncer 1.18.0 is older than 1.21"),
            "{text}"
        );
        assert!(text.contains("max_prepared_statements above 0"), "{text}");
        let unknown = Verdict::Unknown("its admin console at pgbouncer:6432 doesn't answer".into());
        let text = resilience_report(&cfg, "db", &[], Some(&unknown));
        assert!(text.contains("  warning: can't tell"), "{text}");
        assert!(!text.contains("NOT MET"), "{text}");
        let ok = judge(
            "PgBouncer 1.24.1",
            &[("max_prepared_statements".into(), "200".into())],
        );
        let text = resilience_report(&cfg, "db", &[], Some(&ok));
        assert!(!text.contains("warning"), "{text}");
        assert!(text.contains("max_prepared_statements = 200"), "{text}");
    }

    #[test]
    fn outbound_webhooks_hide_the_query_and_the_secret() {
        let t: toml::Table = toml::from_str(
            "[[webhooks]]\nname = 'crm'\nurl = 'https://hooks.example/in?key=s3cr3t'\n\
             events = ['content.*']\nsecret_env = 'HAMMERWRIGHT_UNSET_TEST_VAR'",
        )
        .unwrap();
        let list: Vec<toml::Table> = t["webhooks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_table().unwrap().clone())
            .collect();
        let text = webhooks_report(&list);
        assert!(text.contains("crm"), "{text}");
        assert!(
            text.contains("https://hooks.example/in?… (query hidden)"),
            "{text}"
        );
        assert!(!text.contains("s3cr3t"), "{text}");
        assert!(text.contains("NOT SET"), "{text}");
    }

    #[test]
    fn webhook_url_query_is_hidden() {
        assert_eq!(
            redact_url("https://cdn.example/purge"),
            "https://cdn.example/purge"
        );
        assert_eq!(
            redact_url("https://cdn.example/purge?key=s3cret"),
            "https://cdn.example/purge?… (query hidden)"
        );
    }

    #[test]
    fn cdn_report_shows_the_settings() {
        let off = cdn_report(&Default::default());
        assert!(off.contains("off"), "{off}");
        let on: engine_core::cdn::CdnConfig = toml::from_str(
            "enabled = true\nkey_prefix = 'b-'\nshared_max_age = 300\npurge = 'webhook'\n\
             [webhook]\nurl = 'https://purge.example/'\ntoken_env = 'HAMMERWRIGHT_UNSET_TEST_VAR'",
        )
        .unwrap();
        let text = cdn_report(&on);
        assert!(text.contains("prefixed `b-`"), "{text}");
        assert!(
            text.contains("max-age=300, stale-while-revalidate=60"),
            "{text}"
        );
        assert!(
            text.contains("webhook POST https://purge.example/"),
            "{text}"
        );
        assert!(text.contains("NOT SET"), "{text}");
    }

    #[cfg(feature = "content")]
    #[test]
    fn roles_report_names_every_extra_right() {
        let mut r = engine_db::roles::Rights {
            role: "blog_app".into(),
            superuser: false,
            create_role: false,
            create_db: false,
            bypass_rls: false,
            create_in_schema: false,
            owned_tables: 0,
            public_connect: false,
        };
        let text = roles_report(&Ok(r.clone()), true, Target::Site);
        assert!(text.contains("blog_app: rows only"), "{text}");
        assert!(text.contains("ENGINE_DATABASE_OWNER_URL"), "{text}");
        r.superuser = true;
        r.owned_tables = 12;
        r.public_connect = true;
        let text = roles_report(&Ok(r), false, Target::Site);
        assert!(text.contains("MORE THAN ROWS"), "{text}");
        assert!(text.contains("superuser"), "{text}");
        assert!(text.contains("owns 12 table(s)"), "{text}");
        assert!(text.contains("FROM PUBLIC"), "{text}");
        assert!(text.contains("engine migrate roles"), "{text}");
    }

    #[test]
    fn report_says_what_and_why() {
        let r = Resources {
            cpus: 4,
            memory: 8 << 30,
        };
        let cfg = LimitsConfig {
            blocking_threads: Some(100),
            ..Default::default()
        };
        let sec = SectionOverrides {
            db_connections: Some(3),
            ..Default::default()
        };
        let l = Limits::size(r, &cfg, &sec);
        let text = report("4 (test)", "8192 MiB (test)", Some("Test"), l, &cfg, &sec);
        assert!(text.contains("CPUs    4 (test)"), "{text}");
        assert!(text.contains("set by [limits] blocking_threads"), "{text}");
        assert!(text.contains("set by [database] max_connections"), "{text}");
        assert!(text.contains("auto: one per CPU"), "{text}");
        assert!(text.contains("128 MiB"), "{text}");
        assert!(
            text.lines()
                .any(|l| l.contains("blocking threads") && l.contains("100"))
        );
    }
}
