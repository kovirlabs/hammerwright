//! `[database]` in `site.toml`.
//!
//! ```toml
//! [database]
//! url = "postgres://engine@localhost/example"
//! max_connections = 5   # optional: sized from the machine when unset
//! ```
//!
//! `ENGINE_DATABASE_URL` overrides `url`, so passwords can stay out of the
//! site folder; `ENGINE_DATABASE_MAX_CONNECTIONS` overrides
//! `max_connections`. Unset, the pool has
//! `engine_core::limits::db_connections` connections (CPUs + 4, 4 to 32).
//!
//! Migrations may run as a login of their own, the schema's owner:
//! `ENGINE_DATABASE_OWNER_URL` (or `[database] owner_url`). Only `engine
//! migrate` reads it ([`Databases::owner_from_site`]); the server, jobs and
//! other commands use `url`, a role that may read and write rows and no
//! more (see [`crate::roles`]).
//!
//! Database resilience (DECISIONS.md, "Database resilience"; guide:
//! `docs/content/docs/scale-out.md`):
//!
//! ```toml
//! [database]
//! # Several hosts: the one that takes writes is used, and a failover is
//! # followed without a restart.
//! url = "postgres://engine@db1,db2/example?target_session_attrs=read-write"
//! replica_urls = ["postgres://engine@db2/example"]  # signed-out page reads
//! replica_max_lag = 5          # seconds; a replica further behind is left out
//! pooler = "transaction"       # the url is a PgBouncer in transaction mode
//!                              # (1.21+, max_prepared_statements > 0)
//! direct_url = "postgres://engine@db1,db2/example?target_session_attrs=read-write"
//! ```
//!
//! Environment: `ENGINE_DATABASE_REPLICA_URLS` (comma- or
//! space-separated), `ENGINE_DATABASE_REPLICA_MAX_LAG`,
//! `ENGINE_DATABASE_POOLER`, `ENGINE_DATABASE_DIRECT_URL`.
//!
//! Accounts may live in a database of their own, with logins of its own
//! (DECISIONS.md, "Two pools and migration targets"):
//!
//! ```toml
//! [database]
//! url = "postgres://blog_app@localhost/blog"
//! users_url = "postgres://blog_users_app@localhost/blog_users"
//! # users_owner_url, users_direct_url, users_replica_urls: as their
//! # counterparts above; `pooler` and `replica_max_lag` hold for both.
//! ```
//!
//! Environment: `ENGINE_DATABASE_USERS_URL`,
//! `ENGINE_DATABASE_USERS_OWNER_URL`, `ENGINE_DATABASE_USERS_DIRECT_URL`,
//! `ENGINE_DATABASE_USERS_REPLICA_URLS`. Without `users_url` the site has
//! one database. With it, `max_connections` is still the total: the two
//! pools divide it ([`split_connections`]).
//!
//! PostgreSQL is the only database. A `sqlite:` URL (accepted up to 0.7) is
//! refused with a message saying what to do instead.

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::migrate::Target;

/// Environment variable that overrides `[database] url`.
pub const URL_ENV: &str = "ENGINE_DATABASE_URL";

/// Environment variable that overrides `[database] owner_url`.
pub const OWNER_URL_ENV: &str = "ENGINE_DATABASE_OWNER_URL";

/// Environment variable that overrides `max_connections`.
pub const MAX_ENV: &str = engine_core::limits::DB_MAX_ENV;

/// Environment variable that overrides `[database] replica_urls`.
pub const REPLICA_URLS_ENV: &str = "ENGINE_DATABASE_REPLICA_URLS";
/// Environment variable that overrides `[database] replica_max_lag`.
pub const REPLICA_MAX_LAG_ENV: &str = "ENGINE_DATABASE_REPLICA_MAX_LAG";
/// Environment variable that overrides `[database] pooler`.
pub const POOLER_ENV: &str = "ENGINE_DATABASE_POOLER";
/// Environment variable that overrides `[database] direct_url`.
pub const DIRECT_URL_ENV: &str = "ENGINE_DATABASE_DIRECT_URL";

/// Environment variable that overrides `[database] users_url`.
pub const USERS_URL_ENV: &str = "ENGINE_DATABASE_USERS_URL";
/// Environment variable that overrides `[database] users_owner_url`.
pub const USERS_OWNER_URL_ENV: &str = "ENGINE_DATABASE_USERS_OWNER_URL";
/// Environment variable that overrides `[database] users_direct_url`.
pub const USERS_DIRECT_URL_ENV: &str = "ENGINE_DATABASE_USERS_DIRECT_URL";
/// Environment variable that overrides `[database] users_replica_urls`.
pub const USERS_REPLICA_URLS_ENV: &str = "ENGINE_DATABASE_USERS_REPLICA_URLS";

/// A replica further behind than this serves no reads, by default.
pub const DEFAULT_REPLICA_MAX_LAG: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Section {
    url: Option<String>,
    owner_url: Option<String>,
    max_connections: Option<u32>,
    #[serde(default)]
    replica_urls: Vec<String>,
    replica_max_lag: Option<f64>,
    pooler: Option<String>,
    direct_url: Option<String>,
    users_url: Option<String>,
    users_owner_url: Option<String>,
    users_direct_url: Option<String>,
    #[serde(default)]
    users_replica_urls: Vec<String>,
}

impl Section {
    /// Without its users database when the environment names the site's
    /// ([`users_url_ignored`]).
    fn drop_replaced(&mut self, url_from_env: bool) {
        if url_from_env {
            self.users_url = None;
            self.users_owner_url = None;
            self.users_direct_url = None;
            self.users_replica_urls = Vec::new();
        }
    }

    fn read(section: Option<&toml::Table>) -> Result<Section> {
        match section {
            Some(t) => t
                .clone()
                .try_into()
                .map_err(|e| anyhow::anyhow!("[database]: {e}")),
            None => Ok(Section::default()),
        }
    }
}

/// An environment variable that is set and not blank.
/// Whether the environment names the site's database and `site.toml` a users
/// database: that `users_url` belongs to the `url` beside it, which the
/// environment replaced, so it is not used (a new site's `site.toml` names
/// both of the databases in its own `compose.yml`).
pub fn users_url_ignored(section: Option<&toml::Table>) -> bool {
    env(URL_ENV).is_some()
        && env(USERS_URL_ENV).is_none()
        && section.is_some_and(|s| s.contains_key("users_url"))
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty())
}

fn url_list(v: &str) -> Vec<String> {
    v.split([',', ' ', '\n'])
        .filter(|u| !u.trim().is_empty())
        .map(|u| u.trim().to_string())
        .collect()
}

/// `max` connections divided between the site's pool and the users pool
/// (site, users): a quarter, rounded up, for users, whose queries are short
/// lookups by key. `max` is at least 2.
pub fn split_connections(max: u32) -> (u32, u32) {
    let users = max.div_ceil(4);
    (max - users, users)
}

/// A site's databases as configured: the site's own, and the users
/// database when it is a separate one.
#[derive(Debug, Clone)]
pub struct Databases {
    pub site: DbConfig,
    pub users: Option<DbConfig>,
}

impl Databases {
    /// Read `[database]` plus the environment, as the request logins.
    /// `Ok(None)` when neither names a database.
    pub fn from_site(section: Option<&toml::Table>) -> Result<Option<Self>> {
        let mut s = Section::read(section)?;
        s.drop_replaced(env(URL_ENV).is_some());
        let site = DbConfig::whole_from_site(section)?;
        let users_url = env(USERS_URL_ENV).or(s.users_url);
        let direct_url = env(USERS_DIRECT_URL_ENV).or(s.users_direct_url);
        let replica_urls = env(USERS_REPLICA_URLS_ENV)
            .map(|v| url_list(&v))
            .unwrap_or(s.users_replica_urls);
        let owner = env(USERS_OWNER_URL_ENV).or(s.users_owner_url);
        let Some(url) = users_url else {
            // Half a configuration is a mistake, never one database by
            // accident.
            if direct_url.is_some() || owner.is_some() || !replica_urls.is_empty() {
                bail!(
                    "[database] users_owner_url, users_direct_url and users_replica_urls need \
                     users_url ({USERS_URL_ENV}), the users database's own URL"
                );
            }
            return Ok(site.map(|site| Databases { site, users: None }));
        };
        let Some(mut site) = site else {
            bail!("[database] users_url needs url ({URL_ENV}), the site's own database");
        };
        if site.max_connections < 2 {
            bail!(
                "[database] max_connections must be at least 2 with users_url: the site's and \
                 the users database's pools share it"
            );
        }
        let (site_max, users_max) = split_connections(site.max_connections);
        site.max_connections = site_max;
        let users = DbConfig {
            url,
            max_connections: users_max,
            replica_urls,
            replica_max_lag: site.replica_max_lag,
            pooler: site.pooler,
            direct_url,
            target: Target::Users,
        };
        users.check_all().context("[database] users_url")?;
        let all = Databases {
            site,
            users: Some(users),
        };
        all.check_apart()?;
        Ok(Some(all))
    }

    /// The schema owners' logins, for migrations: `ENGINE_DATABASE_OWNER_URL`
    /// or `[database] owner_url`, and `ENGINE_DATABASE_USERS_OWNER_URL` or
    /// `users_owner_url`; each falls back to its request login.
    pub fn owner_from_site(section: Option<&toml::Table>) -> Result<Option<Self>> {
        let Some(mut all) = Self::from_site(section)? else {
            return Ok(None);
        };
        let mut s = Section::read(section)?;
        s.drop_replaced(env(URL_ENV).is_some());
        if let Some(url) = env(OWNER_URL_ENV).or(s.owner_url) {
            all.site.url = url;
            all.site.check_url()?;
        }
        if let Some(users) = all.users.as_mut()
            && let Some(url) = env(USERS_OWNER_URL_ENV).or(s.users_owner_url)
        {
            users.url = url;
            users.check_url()?;
        }
        all.check_apart()?;
        Ok(Some(all))
    }

    /// Two URLs of one database would run both migration sets into one
    /// history while each pool looked for its own.
    fn check_apart(&self) -> Result<()> {
        let Some(users) = &self.users else {
            return Ok(());
        };
        let places = |c: &DbConfig| -> Result<Vec<(String, u16, String)>> {
            Ok(c.candidates()?
                .0
                .iter()
                .map(|o| {
                    let db = o.get_database().unwrap_or(o.get_username());
                    (o.get_host().to_string(), o.get_port(), db.to_string())
                })
                .collect())
        };
        let site = places(&self.site)?;
        if places(users)?.iter().any(|p| site.contains(p)) {
            bail!(
                "[database] users_url names the site's own database ({}): give it a database of \
                 its own (`engine migrate roles`), or leave it out for one database",
                users.redacted_url()
            );
        }
        Ok(())
    }

    /// Each database's settings with what it holds.
    pub fn each(&self) -> impl Iterator<Item = &DbConfig> {
        std::iter::once(&self.site).chain(&self.users)
    }
}

/// What `url` reaches: the server itself, or a pooler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pooler {
    /// The server, or a pooler in session mode: a connection is a session.
    #[default]
    Session,
    /// PgBouncer (or alike) in transaction mode: a session lasts one
    /// transaction. Nothing relies on session state (no `SET`, no
    /// `LISTEN`, no session advisory lock) on `url`; those use
    /// `direct_url`. Prepared statements stay on, so it must be
    /// PgBouncer 1.21 or later with `max_prepared_statements` above 0
    /// (`crate::pooler` checks).
    Transaction,
}

impl Pooler {
    fn parse(s: &str) -> Result<Pooler> {
        match s.trim() {
            "" | "none" | "session" => Ok(Pooler::Session),
            "transaction" => Ok(Pooler::Transaction),
            other => bail!(
                "[database] pooler = \"{other}\": expected \"transaction\" (PgBouncer in \
                 transaction mode) or \"session\" (the default)"
            ),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Pooler::Session => "session",
            Pooler::Transaction => "transaction",
        }
    }
}

#[derive(Clone)]
pub struct DbConfig {
    pub url: String,
    pub max_connections: u32,
    /// Streaming replicas for signed-out page reads (`failover`).
    pub replica_urls: Vec<String>,
    pub replica_max_lag: std::time::Duration,
    pub pooler: Pooler,
    /// A URL that reaches the server itself, not a pooler: `LISTEN` and
    /// the publish lock use it. `None`: `url`.
    pub direct_url: Option<String>,
    /// Which of the site's databases it is (its settings' names).
    pub target: Target,
}

impl std::fmt::Debug for DbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbConfig")
            .field("url", &self.redacted_url())
            .field("max_connections", &self.max_connections)
            .field(
                "replica_urls",
                &self
                    .replica_urls
                    .iter()
                    .map(|u| redact(u))
                    .collect::<Vec<_>>(),
            )
            .field("replica_max_lag", &self.replica_max_lag)
            .field("pooler", &self.pooler)
            .field("direct_url", &self.direct_url.as_deref().map(redact))
            .finish()
    }
}

impl DbConfig {
    pub fn new(url: impl Into<String>) -> Self {
        DbConfig {
            url: url.into(),
            max_connections: engine_core::limits::db_connections(engine_core::resources::get()),
            replica_urls: Vec::new(),
            replica_max_lag: DEFAULT_REPLICA_MAX_LAG,
            pooler: Pooler::Session,
            direct_url: None,
            target: Target::Site,
        }
    }

    /// The site's own database from `[database]` plus the environment
    /// ([`Databases::from_site`], its `site` part). `Ok(None)` when neither
    /// names a database.
    pub fn from_site(section: Option<&toml::Table>) -> Result<Option<Self>> {
        Ok(Databases::from_site(section)?.map(|d| d.site))
    }

    /// The site's database with every connection of `max_connections`,
    /// before a users database takes its part.
    fn whole_from_site(section: Option<&toml::Table>) -> Result<Option<Self>> {
        let mut cfg = Self::from_parts(section, std::env::var(URL_ENV).ok())?;
        if let (Some(c), Ok(v)) = (cfg.as_mut(), std::env::var(MAX_ENV)) {
            c.max_connections = v
                .trim()
                .parse()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| anyhow::anyhow!("{MAX_ENV} must be a whole number above 0"))?;
        }
        if let Some(c) = cfg.as_mut() {
            if let Some(v) = env(REPLICA_URLS_ENV) {
                c.replica_urls = url_list(&v);
            }
            if let Some(v) = env(REPLICA_MAX_LAG_ENV) {
                c.replica_max_lag = max_lag(v.trim().parse().ok(), REPLICA_MAX_LAG_ENV)?;
            }
            if let Some(v) = env(POOLER_ENV) {
                c.pooler = Pooler::parse(&v)?;
            }
            if let Some(v) = env(DIRECT_URL_ENV) {
                c.direct_url = Some(v);
            }
            c.check_all()?;
        }
        Ok(cfg)
    }

    fn from_parts(section: Option<&toml::Table>, env_url: Option<String>) -> Result<Option<Self>> {
        let s = Section::read(section)?;
        let url = env_url.filter(|u| !u.trim().is_empty()).or(s.url);
        let Some(url) = url else {
            return Ok(None);
        };
        let max = s
            .max_connections
            .unwrap_or_else(|| engine_core::limits::db_connections(engine_core::resources::get()));
        if max == 0 {
            bail!("[database] max_connections must be at least 1");
        }
        let cfg = DbConfig {
            url,
            max_connections: max,
            replica_urls: s.replica_urls,
            replica_max_lag: match s.replica_max_lag {
                Some(v) => max_lag(Some(v), "[database] replica_max_lag")?,
                None => DEFAULT_REPLICA_MAX_LAG,
            },
            pooler: Pooler::parse(s.pooler.as_deref().unwrap_or(""))?,
            direct_url: s.direct_url,
            target: Target::Site,
        };
        cfg.check_all()?;
        Ok(Some(cfg))
    }

    /// [`DbConfig::check_url`] for every URL.
    fn check_all(&self) -> Result<()> {
        self.check_url()?;
        hosts(&self.url)?;
        for u in self.replica_urls.iter().chain(&self.direct_url) {
            DbConfig::new(u.clone()).check_url()?;
            hosts(u)?;
        }
        Ok(())
    }

    /// One set of connection settings per host of `url` (one unless it is
    /// a multi-host URL), and whether only a writable host will do
    /// (`target_session_attrs=read-write`).
    pub fn candidates(&self) -> Result<(Vec<sqlx::postgres::PgConnectOptions>, bool)> {
        Self::candidates_of(&self.url)
    }

    pub(crate) fn candidates_of(
        url: &str,
    ) -> Result<(Vec<sqlx::postgres::PgConnectOptions>, bool)> {
        use std::str::FromStr;
        DbConfig::new(url).check_url()?;
        let (urls, rw) = hosts(url)?;
        let opts = urls
            .iter()
            .map(|u| {
                sqlx::postgres::PgConnectOptions::from_str(u)
                    .with_context(|| format!("database url {}", redact(url)))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((opts, rw))
    }

    /// What `engine doctor` warns about: `pooler` not matching what the
    /// URLs look like (PgBouncer's port is 6432, or a host named so).
    pub fn pooler_warnings(&self) -> Vec<String> {
        let pooled = |url: &str| {
            Self::candidates_of(url).is_ok_and(|(o, _)| {
                o.iter().any(|o| {
                    let h = o.get_host().to_ascii_lowercase();
                    o.get_port() == 6432 || h.contains("pgbouncer") || h.contains("pooler")
                })
            })
        };
        let (url, direct) = match self.target {
            Target::Site | Target::Both => ("url", "direct_url"),
            Target::Users => ("users_url", "users_direct_url"),
        };
        let mut w = Vec::new();
        match self.pooler {
            Pooler::Session if pooled(&self.url) => w.push(format!(
                "{url} looks like PgBouncer (port 6432 or its host name) but [database] pooler \
                 isn't set: in transaction mode set pooler = \"transaction\" and a {direct} \
                 to the server itself, or LISTEN and the publish lock break"
            )),
            Pooler::Session => {}
            Pooler::Transaction => match &self.direct_url {
                None => w.push(format!(
                    "pooler = \"transaction\" without {direct}: LISTEN and the publish lock \
                     go through the pooler, which drops them with each transaction; set \
                     {direct} to the server itself"
                )),
                Some(d) if d == &self.url => w.push(format!(
                    "{direct} is the same as {url}: with pooler = \"transaction\" it must reach \
                     the server itself, not the pooler"
                )),
                Some(d) if pooled(d) => w.push(format!(
                    "{direct} looks like PgBouncer (port 6432 or its host name): it must reach \
                     the server itself"
                )),
                Some(_) => {}
            },
        }
        w
    }

    /// The URL `LISTEN` and the publish lock use: `direct_url`, else `url`.
    pub fn direct(&self) -> &str {
        self.direct_url.as_deref().unwrap_or(&self.url)
    }

    /// Error unless the URL names a PostgreSQL database.
    pub fn check_url(&self) -> Result<()> {
        let scheme = self.url.split_once("://").map(|(s, _)| s).unwrap_or("");
        match scheme {
            "postgres" | "postgresql" => Ok(()),
            _ if self.url.starts_with("sqlite:") => bail!(
                "database url {} names a SQLite database, and this engine no longer supports \
                 SQLite (since 0.8 PostgreSQL is the only database). Create a PostgreSQL \
                 database for the site (`engine new --preset cms` writes a compose.yml that \
                 runs one in Docker; or use a PostgreSQL server), set ENGINE_DATABASE_URL (or \
                 [database] url in site.toml) to its postgres:// URL, then run `engine \
                 migrate`. The site's migrations/sqlite/ folder is no longer used.",
                self.redacted_url()
            ),
            _ => bail!(
                "database url {} must start with postgres:// (PostgreSQL is the only database)",
                self.redacted_url()
            ),
        }
    }

    /// The sqlx connection settings of the URL (its first host, for a
    /// multi-host URL).
    pub fn connect_options(&self) -> Result<sqlx::postgres::PgConnectOptions> {
        Ok(self.candidates()?.0.remove(0))
    }

    /// The URL with any password replaced by `***`, for messages.
    pub fn redacted_url(&self) -> String {
        redact(&self.url)
    }
}

fn max_lag(v: Option<f64>, what: &str) -> Result<std::time::Duration> {
    match v {
        Some(s) if s.is_finite() && s > 0.0 && s <= 3600.0 => {
            Ok(std::time::Duration::from_secs_f64(s))
        }
        _ => bail!("{what} must be a number of seconds above 0 (at most 3600)"),
    }
}

/// Split a multi-host URL (`postgres://u:p@h1:5432,h2/db?...`) into one URL
/// per host, without `target_session_attrs` (sqlx doesn't know it), and
/// whether that asked for a writable host. A one-host URL without it comes
/// back unchanged.
pub fn hosts(url: &str) -> Result<(Vec<String>, bool)> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Ok((vec![url.to_string()], false));
    };
    let (authority, tail) = match rest.find(['/', '?']) {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let (userinfo, hostlist) = match authority.rsplit_once('@') {
        Some((u, h)) => (format!("{u}@"), h),
        None => (String::new(), authority),
    };
    let (path, query) = match tail.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (tail, None),
    };
    let mut rw = false;
    let mut kept = Vec::new();
    let mut had_attrs = false;
    for pair in query.into_iter().flat_map(|q| q.split('&')) {
        match pair.split_once('=') {
            Some(("target_session_attrs", v)) => {
                had_attrs = true;
                rw = match v {
                    "read-write" | "primary" => true,
                    "any" => false,
                    other => bail!(
                        "database url {}: target_session_attrs={other} isn't supported (use \
                         read-write or any; replicas go in replica_urls)",
                        redact(url)
                    ),
                }
            }
            _ => kept.push(pair),
        }
    }
    let list: Vec<&str> = hostlist.split(',').collect();
    if list.len() == 1 && !had_attrs {
        return Ok((vec![url.to_string()], false));
    }
    if list.iter().any(|h| h.trim().is_empty()) {
        bail!(
            "database url {}: an empty host in the host list",
            redact(url)
        );
    }
    let q = if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    };
    Ok((
        list.iter()
            .map(|h| format!("{scheme}://{userinfo}{h}{path}{q}"))
            .collect(),
        rw,
    ))
}

/// Replace the password in `scheme://user:password@host/...` with `***`.
pub fn redact(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let (authority, tail) = match rest.find(['/', '?']) {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return url.to_string();
    };
    let user = userinfo.split(':').next().unwrap_or("");
    if userinfo.contains(':') {
        format!("{scheme}://{user}:***@{host}{tail}")
    } else {
        url.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(s: &str) -> toml::Table {
        toml::from_str(s).unwrap()
    }

    #[test]
    fn env_overrides_file() {
        let t = table("url = 'postgres://a@h/db'\nmax_connections = 3\n");
        let c = DbConfig::from_parts(Some(&t), None).unwrap().unwrap();
        assert_eq!(c.url, "postgres://a@h/db");
        assert_eq!(c.max_connections, 3);
        let c = DbConfig::from_parts(Some(&t), Some("postgresql://b@h/x".into()))
            .unwrap()
            .unwrap();
        assert_eq!(c.url, "postgresql://b@h/x");
        assert!(DbConfig::from_parts(None, None).unwrap().is_none());
        assert!(
            DbConfig::from_parts(Some(&table("typo = 1")), None)
                .unwrap_err()
                .to_string()
                .contains("typo")
        );
        assert!(DbConfig::from_parts(Some(&table("url = 'mysql://x/y'")), None).is_err());
    }

    #[test]
    fn a_users_database_is_optional_and_takes_a_part_of_the_connections() {
        let all = |s: &str| Databases::from_site(Some(&table(s)));
        let one = all("url = 'postgres://a@h/db'\nmax_connections = 8")
            .unwrap()
            .unwrap();
        assert!(one.users.is_none());
        assert_eq!(one.site.max_connections, 8);
        let two = "url = 'postgres://a@h/db'\nmax_connections = 8\npooler = 'transaction'\n\
                   direct_url = 'postgres://a@d/db'\nreplica_max_lag = 2\n\
                   users_url = 'postgres://u@h/db_users'\n";
        let d = all(two).unwrap().unwrap();
        let u = d.users.as_ref().unwrap();
        assert_eq!((d.site.max_connections, u.max_connections), (6, 2));
        // One pooler setting for both; the users database needs its own
        // direct URL (D051).
        assert_eq!(u.pooler, Pooler::Transaction);
        assert_eq!(u.replica_max_lag, d.site.replica_max_lag);
        assert!(d.site.pooler_warnings().is_empty());
        let w = u.pooler_warnings();
        assert!(w[0].contains("without users_direct_url"), "{w:?}");
        assert!(w[0].contains("set users_direct_url to"), "{w:?}");
        let mut looks = DbConfig::new("postgres://u@h:6432/x");
        looks.target = Target::Users;
        let w = looks.pooler_warnings();
        assert!(w[0].starts_with("users_url looks like"), "{w:?}");
        assert!(w[0].contains("a users_direct_url to"), "{w:?}");
        // The owner's logins, each with its request login as the fallback.
        let o = Databases::owner_from_site(Some(&table(&format!(
            "{two}users_owner_url = 'postgres://uo@h/db_users'"
        ))))
        .unwrap()
        .unwrap();
        assert_eq!(o.site.url, "postgres://a@h/db");
        assert_eq!(o.users.unwrap().url, "postgres://uo@h/db_users");
        // `url` from the environment replaces both databases of the file.
        let mut s = Section::read(Some(&table(two))).unwrap();
        s.drop_replaced(false);
        assert!(s.users_url.is_some());
        s.drop_replaced(true);
        assert!(s.users_url.is_none() && s.url.is_some());
        for (bad, why) in [
            ("users_url = 'postgres://u@h/x'", "needs url"),
            (
                "url = 'postgres://a@h/db'\nusers_owner_url = 'postgres://u@h/x'",
                "need users_url",
            ),
            (
                "url = 'postgres://a@h/db'\nusers_url = 'postgres://u@h:5432/db'",
                "the site's own database",
            ),
            (
                "url = 'postgres://a@h/db'\nmax_connections = 1\nusers_url = 'postgres://u@h/x'",
                "at least 2",
            ),
            (
                "url = 'postgres://a@h/db'\nusers_url = 'mysql://u@h/x'",
                "users_url",
            ),
        ] {
            let e = format!("{:#}", all(bad).unwrap_err());
            assert!(e.contains(why), "{bad}: {e}");
        }
    }

    #[test]
    fn the_split_keeps_the_total() {
        for max in 2..=64 {
            let (site, users) = split_connections(max);
            assert_eq!(site + users, max);
            assert!(users >= 1 && site >= users, "{max}: {site} + {users}");
        }
    }

    #[test]
    fn sqlite_urls_are_refused_with_what_to_do() {
        for url in ["sqlite://data/site.db", "sqlite:///abs/x.db", "sqlite:x.db"] {
            let err = DbConfig::from_parts(Some(&table(&format!("url = '{url}'"))), None)
                .unwrap_err()
                .to_string();
            assert!(err.contains("no longer supports SQLite"), "{err}");
            assert!(err.contains("ENGINE_DATABASE_URL"), "{err}");
            assert!(err.contains("engine migrate"), "{err}");
            // The environment variable is checked the same way.
            assert!(DbConfig::from_parts(None, Some(url.into())).is_err());
        }
        assert!(DbConfig::new("sqlite://x.db").connect_options().is_err());
    }

    #[test]
    fn passwords_are_redacted() {
        assert_eq!(
            redact("postgres://u:secret@localhost:5432/db?sslmode=require"),
            "postgres://u:***@localhost:5432/db?sslmode=require"
        );
        assert_eq!(redact("postgres://u@h/db"), "postgres://u@h/db");
        assert_eq!(redact("postgres://h/db"), "postgres://h/db");
        let c = DbConfig::new("postgres://u:p%40ss@h/db");
        assert!(!format!("{c:?}").contains("p%40ss"));
        let err = DbConfig::new("sqlite://u:pw@x").check_url().unwrap_err();
        assert!(!err.to_string().contains(":pw@"), "{err}");
    }

    #[test]
    fn multi_host_urls_split_per_host() {
        let (h, rw) = hosts(
            "postgres://u:p@db1:5432,db2/site?target_session_attrs=read-write&sslmode=disable",
        )
        .unwrap();
        assert!(rw);
        assert_eq!(
            h,
            [
                "postgres://u:p@db1:5432/site?sslmode=disable",
                "postgres://u:p@db2/site?sslmode=disable"
            ]
        );
        let one = "postgres://u@h/db?host=/run/postgresql";
        assert_eq!(hosts(one).unwrap(), (vec![one.to_string()], false));
        let (h, rw) = hosts("postgres://h1,h2/db").unwrap();
        assert_eq!((h.len(), rw), (2, false));
        assert_eq!(
            hosts("postgres://h/db?target_session_attrs=primary").unwrap(),
            (vec!["postgres://h/db".to_string()], true)
        );
        assert!(hosts("postgres://h/db?target_session_attrs=standby").is_err());
        assert!(hosts("postgres://h1,,h2/db").is_err());
        let c = DbConfig::new("postgres://a@x,y:6000/d?target_session_attrs=read-write");
        let (o, rw) = c.candidates().unwrap();
        assert!(rw);
        assert_eq!((o[1].get_host(), o[1].get_port()), ("y", 6000));
        assert_eq!(c.connect_options().unwrap().get_host(), "x");
    }

    #[test]
    fn resilience_keys() {
        let t = table(
            "url = 'postgres://a@h/db'\nreplica_urls = ['postgres://a@r1/db', 'postgres://a@r2/db']\n\
             replica_max_lag = 2.5\npooler = 'transaction'\ndirect_url = 'postgres://a@h:5432/db'\n",
        );
        let c = DbConfig::from_parts(Some(&t), None).unwrap().unwrap();
        assert_eq!(c.replica_urls.len(), 2);
        assert_eq!(c.replica_max_lag, std::time::Duration::from_millis(2500));
        assert_eq!(c.pooler, Pooler::Transaction);
        assert_eq!(c.direct(), "postgres://a@h:5432/db");
        let d = DbConfig::from_parts(Some(&table("url = 'postgres://a@h/db'")), None)
            .unwrap()
            .unwrap();
        assert_eq!(
            (d.replica_max_lag, d.pooler, d.direct()),
            (
                DEFAULT_REPLICA_MAX_LAG,
                Pooler::Session,
                "postgres://a@h/db"
            )
        );
        assert!(c.pooler_warnings().is_empty());
        let mut p = DbConfig::new("postgres://a@bouncer:6432/db");
        assert!(p.pooler_warnings()[0].contains("pooler isn't set"));
        p.pooler = Pooler::Transaction;
        assert!(p.pooler_warnings()[0].contains("without direct_url"));
        p.direct_url = Some("postgres://a@pgbouncer/db".into());
        assert!(p.pooler_warnings()[0].contains("server itself"));
        p.direct_url = Some("postgres://a@db/db".into());
        assert!(p.pooler_warnings().is_empty());
        assert!(
            DbConfig::new("postgres://a@db/db")
                .pooler_warnings()
                .is_empty()
        );
        for bad in [
            "url = 'postgres://a@h/db'\npooler = 'statement'",
            "url = 'postgres://a@h/db'\nreplica_max_lag = 0",
            "url = 'postgres://a@h/db'\nreplica_urls = ['mysql://r/db']",
        ] {
            assert!(
                DbConfig::from_parts(Some(&table(bad)), None).is_err(),
                "{bad}"
            );
        }
    }
}
