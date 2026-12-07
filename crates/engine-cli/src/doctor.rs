//! `engine doctor`: the limits this engine sizes from the machine, each
//! with the formula and whether the site's configuration set it.

use std::path::Path;

use anyhow::Result;
use engine_core::limits::{self, Limits, LimitsConfig, SectionOverrides, Source};

pub fn run(site: &Path) -> Result<()> {
    let (loaded, cdn, hooks, i18n) = if site.join("site.toml").is_file() {
        let (cfg, _) = engine_core::builder::load_config(site)?;
        let i18n = engine_core::i18n::I18n::for_site(&cfg, Some(site));
        (
            Some(cfg.site.name),
            Some(cfg.cache.cdn),
            Some(cfg.webhooks),
            Some(i18n),
        )
    } else {
        (None, None, None, None)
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
    if let Some(hooks) = hooks.as_ref().filter(|h| !h.is_empty()) {
        print!("{}", webhooks_report(hooks));
    }
    if let Some(cdn) = &cdn {
        print!("{}", cdn_report(cdn));
    }
    if loaded.is_some() {
        print!("{}", database(site));
        print!("{}", compartments(site));
    }
    if let Some(i) = &i18n {
        print!("{}", i18n_report(i));
    }
    #[cfg(unix)]
    print!(
        "{}",
        shared_user_report(Path::new(SITES_ROOT), Path::new("/etc/passwd"))
    );
    Ok(())
}

/// Where a many-site host keeps its sites (`deploy/systemd`).
#[cfg(unix)]
const SITES_ROOT: &str = "/srv/hammerwright";

/// Sites of a many-site host that share a Unix user (the owner of their
/// folders), with what that exposes. Empty when there is no such host or
/// every site has its own user. Process-per-site mode only (D006): shared
/// workers, when they come, isolate in the runtime and are not checked here.
#[cfg(unix)]
pub(crate) fn shared_user_report(root: &Path, passwd: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = std::fs::read_dir(root) else {
        return String::new();
    };
    let mut by_uid: std::collections::BTreeMap<u32, Vec<String>> = Default::default();
    for e in entries.flatten() {
        // A site folder is one with a site.toml; not following links.
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir())
            && p.join("site.toml").is_file()
            && let Ok(m) = e.metadata()
        {
            by_uid
                .entry(m.uid())
                .or_default()
                .push(e.file_name().to_string_lossy().into_owned());
        }
    }
    let names = std::fs::read_to_string(passwd).unwrap_or_default();
    let user = |uid: u32| {
        names
            .lines()
            .find_map(|l| {
                let mut f = l.split(':');
                let name = f.next()?;
                (f.nth(1)?.parse::<u32>().ok()? == uid).then(|| name.to_string())
            })
            .unwrap_or_else(|| format!("uid {uid}"))
    };
    let mut out = String::new();
    for (uid, mut sites) in by_uid.into_iter().filter(|(_, s)| s.len() > 1) {
        sites.sort();
        if out.is_empty() {
            out.push_str("\nHost (DECISIONS.md, \"Many sites on one host\")\n");
        }
        out.push_str(&format!(
            "  WARNING     {} sites share the Unix user {}: {}\n",
            sites.len(),
            user(uid),
            sites.join(", ")
        ));
    }
    if !out.is_empty() {
        out.push_str(
            "              each one's engine can see the others' processes and, as the same \
             user,\n              signal them, read their memory, files and credentials \
             (database URL, site key)\n              through /proc/<pid>/root and \
             /run/credentials: one site's flaw reaches them all.\n              Give each \
             site its own user: docs/content/docs/deployment.md, \"Without a user per \
             site\"\n",
        );
    }
    out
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
fn redact_url(url: &str) -> String {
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
    match crate::db::db_config(site) {
        Ok(None) => out.push_str("  none configured\n"),
        Err(e) => out.push_str(&format!("  configuration: {e:#}\n")),
        Ok(Some(cfg)) => {
            let started = std::time::Instant::now();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let r = rt.map_err(anyhow::Error::from).and_then(|rt| {
                rt.block_on(async {
                    let db = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        engine_db::Db::connect(&cfg),
                    )
                    .await
                    .map_err(|_| anyhow::anyhow!("no answer within 5 s"))??;
                    let ms = started.elapsed().as_millis();
                    let rights = engine_db::roles::inspect(&db).await;
                    db.close().await;
                    anyhow::Ok((ms, rights))
                })
            });
            match r {
                Ok((ms, rights)) => {
                    out.push_str(&format!(
                        "  {}  reachable (connected in {ms} ms)\n",
                        cfg.redacted_url(),
                    ));
                    out.push_str(&roles_report(&rights, owner_url_set(site)));
                }
                Err(e) => out.push_str(&format!(
                    "  {}  UNREACHABLE: {e:#}\n  published pages are still served; pages \
                     rendered per request answer 503 and form posts wait in the spool\n",
                    cfg.redacted_url()
                )),
            }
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

/// Whether migrations have a login of their own.
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
fn owner_url_set(site: &Path) -> bool {
    engine_core::secret::read(
        engine_core::secret::DATABASE_OWNER_URL,
        engine_db::config::OWNER_URL_ENV,
    )
    .is_ok_and(|v| v.is_some())
        || engine_core::builder::load_config(site)
            .ok()
            .and_then(|(c, _)| c.database)
            .is_some_and(|d| d.contains_key("owner_url"))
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
fn roles_report(rights: &anyhow::Result<engine_db::roles::Rights>, owner_set: bool) -> String {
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
    out.push_str(if owner_set {
        "  owner role  migrations use ENGINE_DATABASE_OWNER_URL (or [database] owner_url)\n"
    } else {
        "  owner role  not set: migrations use the request login (one login for both; \
         `engine migrate roles --name <site>` prints the SQL for two)\n"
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
    out.push_str(&format!(
        "  {:<54} {:>12}   auto: eight per CPU (glibc's rule, on the CPUs this process may use)\n",
        "allocator arenas",
        8 * engine_core::resources::get().cpus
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

    #[cfg(unix)]
    #[test]
    fn sites_sharing_a_user_are_warned_about() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("srv");
        for s in ["blog", "shop"] {
            std::fs::create_dir_all(root.join(s)).unwrap();
            std::fs::write(root.join(s).join("site.toml"), "").unwrap();
        }
        // Not a site: no site.toml.
        std::fs::create_dir_all(root.join("lost+found")).unwrap();
        let uid = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&root).unwrap().uid()
        };
        let passwd = dir.path().join("passwd");
        std::fs::write(
            &passwd,
            format!("root:x:0:0::/root:/bin/sh\nhammerwright:x:{uid}:{uid}::/:/usr/sbin/nologin\n"),
        )
        .unwrap();
        let text = shared_user_report(&root, &passwd);
        assert!(
            text.contains("2 sites share the Unix user hammerwright: blog, shop"),
            "{text}"
        );
        assert!(text.contains("/run/credentials"), "{text}");
        assert!(text.contains("Without a user per site"), "{text}");
        // One site per user (here: one site), or no host at all: nothing.
        std::fs::remove_dir_all(root.join("shop")).unwrap();
        assert_eq!(shared_user_report(&root, &passwd), "");
        assert_eq!(shared_user_report(&dir.path().join("none"), &passwd), "");
    }
    use engine_core::resources::Resources;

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
        let text = roles_report(&Ok(r.clone()), true);
        assert!(text.contains("blog_app: rows only"), "{text}");
        assert!(text.contains("ENGINE_DATABASE_OWNER_URL"), "{text}");
        r.superuser = true;
        r.owned_tables = 12;
        r.public_connect = true;
        let text = roles_report(&Ok(r), false);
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
