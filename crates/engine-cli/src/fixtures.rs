//! Seeds and fixtures: data a site declares, loaded into its database.
//!
//! * **Seeds** (`engine db seed`): development data, run as often as you
//!   like. `seed/*.toml` (content, as for `engine content seed`: an item
//!   whose slug exists is skipped), then `seed/*.sql` in name order (each in
//!   a transaction; write them to be run again, `INSERT ... ON CONFLICT DO
//!   NOTHING`), then the app crate's seed functions (`App::seed`) in
//!   registration order (the same contract).
//! * **Fixtures** (`engine db fixtures load <name>`, [`FixtureDb`] in Rust
//!   tests): a fixed data set for tests in `fixtures/<name>/`, the same two
//!   file kinds, loaded into a fresh database: every migration applied, then
//!   the `.toml` content (an item that exists is an error: a fixture is the
//!   whole data set) and the `.sql` files in name order. On a fresh
//!   database the result is the same every time, ids included.
//!
//! Content goes through the store the admin uses (validation, revisions,
//! the change log), so a published seed or fixture item is published like
//! any other.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use engine_db::Db;

/// What a seed run or a fixture load did.
#[derive(Debug, Default, Clone)]
pub struct DataReport {
    /// `(type, slug)` of content items created.
    pub created: Vec<(String, String)>,
    /// `(type, slug)` of seed items that existed (left alone).
    pub skipped: Vec<(String, String)>,
    /// SQL files run, relative to the site folder.
    pub sql: Vec<String>,
    /// The app crate's seed functions run.
    pub functions: Vec<String>,
}

impl DataReport {
    fn print(&self, what: &str) {
        for (t, s) in &self.created {
            println!("created {t} `{s}`");
        }
        for f in &self.sql {
            println!("ran {f}");
        }
        for f in &self.functions {
            println!("ran seed function `{f}`");
        }
        println!(
            "{what}: {} item(s) created, {} already there, {} SQL file(s), {} function(s).",
            self.created.len(),
            self.skipped.len(),
            self.sql.len(),
            self.functions.len()
        );
    }
}

/// Files of `dir` with extension `ext`, in name order.
fn files(dir: &Path, ext: &str) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    if dir.is_dir() {
        for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
            let p = e?.path();
            if p.is_file() && p.extension().is_some_and(|x| x == ext) {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

fn rel(site: &Path, p: &Path) -> String {
    p.strip_prefix(site).unwrap_or(p).display().to_string()
}

/// The content of `dir/*.toml` through the store.
#[allow(unused_variables)]
async fn content(
    db: &Db,
    site: &Path,
    dir: &Path,
    existing: Existing,
    author: &str,
    report: &mut DataReport,
) -> Result<()> {
    if files(dir, "toml")?.is_empty() {
        return Ok(());
    }
    #[cfg(feature = "content")]
    {
        let reg = engine_content::Registry::load(site)?;
        let store = engine_content::store::Store::new(db.clone(), std::sync::Arc::new(reg));
        let r = engine_content::seed::seed_from(
            &store,
            dir,
            &engine_content::store::Actor::new(
                engine_content::store::ActorKind::Cli,
                Some(author.to_string()),
            ),
            match existing {
                Existing::Skip => engine_content::seed::Existing::Skip,
                Existing::Fail => engine_content::seed::Existing::Fail,
            },
        )
        .await?;
        report.created.extend(r.created);
        report.skipped.extend(r.skipped);
        Ok(())
    }
    #[cfg(not(feature = "content"))]
    bail!(
        "{} has content (.toml) files, which need the `content` feature; this build lacks it",
        dir.display()
    )
}

#[derive(Clone, Copy)]
enum Existing {
    Skip,
    Fail,
}

/// Each `dir/*.sql`, in name order, each in a transaction.
async fn sql(db: &Db, site: &Path, dir: &Path, report: &mut DataReport) -> Result<()> {
    for f in files(dir, "sql")? {
        let text =
            std::fs::read_to_string(&f).with_context(|| format!("reading {}", f.display()))?;
        let mut tx = db.begin().await?;
        engine_db::sql::raw(&mut tx, &text)
            .await
            .with_context(|| format!("in {}", rel(site, &f)))?;
        tx.commit().await?;
        report.sql.push(rel(site, &f));
    }
    Ok(())
}

/// Run the site's seeds (see the module documentation). Every migration
/// must be applied.
pub async fn seed(db: &Db, site: &Path) -> Result<DataReport> {
    let dir = site.join("seed");
    let mut report = DataReport::default();
    content(db, site, &dir, Existing::Skip, "seed", &mut report).await?;
    sql(db, site, &dir, &mut report).await?;
    for (name, f) in &crate::app::registry().server.seeds {
        f(crate::app::SeedContext::new(db.clone(), site))
            .await
            .with_context(|| format!("seed function `{name}`"))?;
        report.functions.push(name.clone());
    }
    Ok(report)
}

/// The site's fixtures: the folders of `fixtures/`.
pub fn names(site: &Path) -> Result<Vec<String>> {
    let dir = site.join("fixtures");
    let mut out = Vec::new();
    if dir.is_dir() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            if e.file_type()?.is_dir() {
                out.push(e.file_name().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Load fixture `name` (`fixtures/<name>/`) into `db`, whose migrations
/// must be applied: content first, then the SQL files.
pub async fn load(db: &Db, site: &Path, name: &str) -> Result<DataReport> {
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !valid {
        bail!("fixture `{name}`: names are letters, digits, `_` and `-`");
    }
    let dir = site.join("fixtures").join(name);
    if !dir.is_dir() {
        let known = names(site)?;
        bail!(
            "no fixture `{name}` ({} does not exist){}",
            rel(site, &dir),
            if known.is_empty() {
                String::new()
            } else {
                format!("; the site has: {}", known.join(", "))
            }
        );
    }
    let mut report = DataReport::default();
    content(db, site, &dir, Existing::Fail, "fixture", &mut report).await?;
    sql(db, site, &dir, &mut report).await?;
    Ok(report)
}

/// A fresh test database with every migration applied and a fixture
/// loaded: the start of a test that needs known data.
///
/// ```no_run
/// use engine_cli::fixtures::FixtureDb;
/// # async fn t() {
/// let site = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
/// // An app crate installs its registrations first (its migrations,
/// // seeds, queries): `app().install().unwrap();`
/// let Some(f) = FixtureDb::create(site, "default").await else {
///     return; // no ENGINE_TEST_DATABASE_URL: skipped
/// };
/// // ... f.db(), or f.url() for an `engine` process ...
/// f.cleanup().await;
/// # }
/// ```
///
/// To drive the site's server on such a database, see
/// `engine_cli::testing::TestApp` (feature `testing`).
///
/// Uses [`engine_db::testing::TestDb`] (`ENGINE_TEST_DATABASE_URL`;
/// `None` when it is not set, so the test is skipped). Panics when the
/// migrations or the fixture fail: it is for tests.
pub struct FixtureDb {
    test: engine_db::testing::TestDb,
    /// What was loaded.
    pub report: DataReport,
}

impl FixtureDb {
    pub async fn create(site: &Path, fixture: &str) -> Option<FixtureDb> {
        let mut f = Self::migrated(site, &format!("fixture {fixture}")).await?;
        f.report = load(&f.test.db, site, fixture)
            .await
            .unwrap_or_else(|e| panic!("loading fixture `{fixture}`: {e:#}"));
        Some(f)
    }

    /// A fresh test database with every migration applied and no data.
    pub async fn fresh(site: &Path) -> Option<FixtureDb> {
        Self::migrated(site, "fresh database").await
    }

    async fn migrated(site: &Path, what: &str) -> Option<FixtureDb> {
        let test = engine_db::testing::TestDb::create(what).await?;
        let (cfg, _) = engine_core::builder::load_config(site)
            .unwrap_or_else(|e| panic!("site.toml of {}: {e:#}", site.display()));
        crate::life::attach(site, &cfg, &test.db)
            .unwrap_or_else(|e| panic!("the lifecycle of {}: {e:#}", site.display()));
        let migrations = crate::db::migrations_for(site)
            .unwrap_or_else(|e| panic!("the migrations of {}: {e:#}", site.display()));
        test.migrate(&migrations)
            .await
            .unwrap_or_else(|e| panic!("migrating the test database: {e:#}"));
        Some(FixtureDb {
            test,
            report: DataReport::default(),
        })
    }

    /// The test database, for the test client (which drops it when it is
    /// dropped).
    #[cfg(feature = "testing")]
    pub(crate) fn into_test(self) -> engine_db::testing::TestDb {
        self.test
    }

    /// The database, its migrations applied and the fixture loaded.
    pub fn db(&self) -> &Db {
        &self.test.db
    }

    /// Its URL (for an `engine` process: `ENGINE_DATABASE_URL`).
    pub fn url(&self) -> &str {
        &self.test.url
    }

    /// Drop the database.
    pub async fn cleanup(self) {
        self.test.cleanup().await;
    }
}

// ----- the commands ------------------------------------------------------------

#[derive(clap::Subcommand)]
pub(crate) enum DbCmd {
    /// Run the site's seeds: seed/*.toml (content; existing items are
    /// skipped), seed/*.sql and the app crate's seed functions. Safe to run
    /// again.
    Seed {
        #[command(flatten)]
        site: crate::SiteArg,
    },
    /// Fixtures: fixed data sets for tests, in fixtures/<name>/.
    Fixtures {
        #[command(subcommand)]
        cmd: FixturesCmd,
    },
    #[command(flatten)]
    Accounts(crate::db::AccountsCmd),
}

#[derive(clap::Subcommand)]
pub(crate) enum FixturesCmd {
    /// Apply every migration and load a fixture into the site's database,
    /// which should be a fresh one (a test database).
    Load {
        #[command(flatten)]
        site: crate::SiteArg,
        /// The fixture (a folder of fixtures/).
        #[arg(default_value = "default")]
        name: String,
        /// Load even though the database already holds content.
        #[arg(long)]
        force: bool,
    },
    /// List the site's fixtures.
    List {
        #[command(flatten)]
        site: crate::SiteArg,
    },
}

pub(crate) fn db_cmd(cmd: DbCmd) -> Result<()> {
    match cmd {
        DbCmd::Accounts(cmd) => crate::db::accounts_cmd(cmd)?,
        DbCmd::Seed { site } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            let r = c.rt.block_on(seed(&c.db, &site.site))?;
            r.print("Seeded");
        }
        DbCmd::Fixtures {
            cmd: FixturesCmd::List { site },
        } => {
            let n = names(&site.site)?;
            if n.is_empty() {
                println!("No fixtures (add fixtures/<name>/ with .toml and .sql files).");
            }
            for f in n {
                println!("{f}");
            }
        }
        DbCmd::Fixtures {
            cmd: FixturesCmd::Load { site, name, force },
        } => {
            let site = site.site;
            let c = crate::db::connect(&site)?;
            let migrations = crate::db::migrations_for(&site)?;
            let applied = c.rt.block_on(c.pools.apply(&migrations))?;
            if !applied.is_empty() {
                println!("Applied {} migration(s).", applied.len());
            }
            #[cfg(feature = "content")]
            if !force {
                let n = c.rt.block_on(content_items(&c.db, &site))?;
                if n > 0 {
                    bail!(
                        "the database already holds {n} content item(s); fixtures load into a \
                         fresh database (a test one). --force loads anyway"
                    );
                }
            }
            let _ = force;
            let r = c.rt.block_on(load(&c.db, &site, &name))?;
            r.print(&format!("Fixture `{name}`"));
        }
    }
    Ok(())
}

/// How many content items the database holds, all types.
#[cfg(feature = "content")]
async fn content_items(db: &Db, site: &Path) -> Result<i64> {
    let reg = engine_content::Registry::load(site)?;
    let names: Vec<String> = reg.types().map(|t| t.name.clone()).collect();
    let store = engine_content::store::Store::new(db.clone(), std::sync::Arc::new(reg));
    let mut n = 0;
    for t in names {
        n += store
            .count(&t, &engine_content::store::ListQuery::default())
            .await?;
    }
    Ok(n)
}
