//! The App crate API: a site as a Rust crate of its own.
//!
//! A site crate's `main.rs` builds an [`App`], registers what the site adds
//! to the engine, and runs it:
//!
//! ```no_run
//! use engine_cli::{App, clap};
//!
//! fn main() -> std::process::ExitCode {
//!     App::new()
//!         // .route("/signups/", post(add_signup))      HTTP handlers
//!         // .query("recent", "SELECT ... LIMIT $1")     named SQL for templates
//!         // .job("signup.welcome", welcome)             job handlers
//!         // .on_publish(log_publish)                    lifecycle hooks
//!         .command(clap::Command::new("stats"), |cx| {
//!             // An extra command: `<binary> stats --site DIR`.
//!             println!("stats for {}", cx.site.display());
//!             Ok(())
//!         })
//!         .run()
//! }
//! ```
//!
//! [`App::run`] is the whole `engine` command line (`new`, `dev`, `build`,
//! `serve`, `doctor`, `migrate`...) plus the site's own commands; the stock
//! `engine` binary is `App::new().run()`.
//!
//! Everything is registered before the command line is parsed and resolved
//! once, at startup: handlers are mounted on the server's router next to
//! the engine's own routes (no lookup of their own per request), queries
//! are prepared against the database when the site starts (a typo fails
//! the start, not a page), job handlers join the engine's in the worker's
//! table, hooks are called from the places that already exist (the publish
//! listener's batch reports, accepted form posts). A site that registers
//! nothing gets exactly the stock engine.
//!
//! What a site can register depends on the features it builds the engine
//! with (`engine-cli = { ..., features = ["app"] }`): handlers, queries and
//! migrations need the database (any of `content`, `auth`, `forms`, `jobs`,
//! `media`, `realtime`), jobs need `jobs`, [`App::on_publish`] needs `publish` and
//! [`App::on_form_submitted`] needs `forms`; [`Context::notify`],
//! [`Context::live`] and [`App::live_public`] need `realtime`.
//!
//! The documentation's "App crates" page walks through an example
//! (`examples/custom-app`).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::OnceLock;

use anyhow::Result;

#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
pub use server_side::*;

/// Paths the engine's own routes live under; a site's handlers go
/// elsewhere (also checked by `engine generate handler`).
pub(crate) const RESERVED: &[&str] = &[
    "/_engine/",
    "/admin",
    "/account",
    "/api/v1/",
    "/media/",
    "/.well-known/oauth-authorization-server",
    "/.well-known/oauth-protected-resource",
];

/// The engine prefix `path` falls under, if any: whole segments, so
/// `/admin` and `/admin/...` but not `/administration/`.
pub(crate) fn reserved_prefix(path: &str) -> Option<&'static str> {
    RESERVED.iter().copied().find(|r| {
        let base = r.trim_end_matches('/');
        path == base
            || path
                .strip_prefix(base)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// A site's additions to the engine, registered before [`App::run`].
#[must_use = "an App does nothing until `.run()`"]
pub struct App {
    reg: Registry,
    tasks: Vec<Task>,
    errors: Vec<String>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

/// What the engine looks up at startup (set once by [`App::run`]).
#[derive(Default)]
pub(crate) struct Registry {
    #[cfg(any(
        feature = "content",
        feature = "auth",
        feature = "forms",
        feature = "jobs",
        feature = "media",
        feature = "realtime"
    ))]
    pub(crate) server: server_side::Parts,
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

/// The site crate's registrations (empty for the stock binary, and in unit
/// tests that never ran an [`App`]).
#[cfg(any(
    feature = "content",
    feature = "auth",
    feature = "forms",
    feature = "jobs",
    feature = "media",
    feature = "realtime"
))]
pub(crate) fn registry() -> &'static Registry {
    REGISTRY.get_or_init(Registry::default)
}

impl App {
    /// An app with nothing registered: the stock `engine`.
    pub fn new() -> Self {
        App {
            reg: Registry::default(),
            tasks: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// An extra command, `<binary> <name> [--site DIR] ...`, run by `run`
    /// with the parsed arguments. A `--site` argument (default `.`) is
    /// added unless the command defines one. The name may not be one of the
    /// engine's own commands.
    pub fn command<F>(mut self, command: clap::Command, run: F) -> Self
    where
        F: Fn(&TaskContext) -> Result<()> + Send + Sync + 'static,
    {
        let name = command.get_name().to_string();
        if crate::engine_commands().contains(&name) {
            self.errors.push(format!(
                "command `{name}`: the engine has a command of that name"
            ));
        } else if self.tasks.iter().any(|t| t.name() == name) {
            self.errors
                .push(format!("command `{name}` is registered twice"));
        }
        let command = if command.get_arguments().any(|a| a.get_id() == "site") {
            command
        } else {
            command.arg(
                clap::Arg::new("site")
                    .short('s')
                    .long("site")
                    .default_value(".")
                    .value_parser(clap::value_parser!(PathBuf))
                    .help("Site folder (the one holding site.toml)."),
            )
        };
        self.tasks.push(Task {
            command,
            run: Box::new(run),
        });
        self
    }

    /// Put the registrations in place without running the command line:
    /// for a test of a site crate that uses the engine as a library
    /// ([`crate::fixtures::FixtureDb`] needs the crate's migrations, a test
    /// client its handlers). The first install of a process wins; later
    /// ones are ignored (a test binary installs the same `app()` in every
    /// test). Refused registrations are an error.
    pub fn install(self) -> Result<()> {
        if !self.errors.is_empty() {
            anyhow::bail!("{}", self.errors.join("; "));
        }
        let _ = REGISTRY.set(self.reg);
        Ok(())
    }

    /// Run the command line: the engine's commands plus the site's. Any
    /// registration that was refused (a reserved path, a duplicate name...)
    /// is reported here and nothing runs.
    pub fn run(self) -> ExitCode {
        if !self.errors.is_empty() {
            for e in &self.errors {
                eprintln!("error: {e}");
            }
            return ExitCode::FAILURE;
        }
        if REGISTRY.set(self.reg).is_err() {
            eprintln!("error: App::run was called twice");
            return ExitCode::FAILURE;
        }
        crate::main_with(&self.tasks)
    }
}

type TaskFn = Box<dyn Fn(&TaskContext) -> Result<()> + Send + Sync>;

/// A site crate's command (see [`App::command`]).
pub(crate) struct Task {
    command: clap::Command,
    run: TaskFn,
}

impl Task {
    pub(crate) fn name(&self) -> &str {
        self.command.get_name()
    }

    pub(crate) fn command(&self) -> clap::Command {
        self.command.clone()
    }

    pub(crate) fn run(&self, args: &clap::ArgMatches) -> Result<()> {
        let site = args
            .try_get_one::<PathBuf>("site")
            .ok()
            .flatten()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        (self.run)(&TaskContext {
            args: args.clone(),
            site,
        })
    }
}

/// What a site's command gets.
pub struct TaskContext {
    /// The command's parsed arguments.
    pub args: clap::ArgMatches,
    /// The site folder (`--site`).
    pub site: PathBuf,
}

impl TaskContext {
    /// Connect to the site's database (`[database]`, or
    /// `ENGINE_DATABASE_URL`), failing unless every migration is applied.
    /// The connection comes with a runtime to run queries on
    /// (`conn.rt.block_on(...)`).
    #[cfg(any(
        feature = "content",
        feature = "auth",
        feature = "forms",
        feature = "jobs",
        feature = "media",
        feature = "realtime"
    ))]
    pub fn connect(&self) -> Result<Conn> {
        let c = crate::db::connect(&self.site)?;
        c.ensure_migrated()?;
        Ok(c)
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
mod server_side {
    use std::collections::{BTreeMap, HashMap};
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use anyhow::{Context as _, Result};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::MethodRouter;
    use engine_core::builder::SiteExtension;
    use engine_core::tags::{self, CacheTag};
    use engine_db::{Arg, Db, Migration};
    use minijinja::Value;
    use minijinja::value::{Rest, ValueKind};

    pub use crate::db::Conn;

    use super::App;
    use crate::server::CurrentRenderer;

    /// Job kinds of the engine's own handlers.
    #[cfg(feature = "jobs")]
    const RESERVED_JOBS: &[&str] = &["engine.", "mail.", "payments."];

    #[cfg(any(feature = "jobs", feature = "publish", feature = "forms"))]
    pub(crate) type BoxFuture<T> = std::pin::Pin<Box<dyn Future<Output = T> + Send>>;

    /// A job handler of the site.
    #[cfg(feature = "jobs")]
    pub(crate) type JobFn = Arc<dyn Fn(JobContext) -> BoxFuture<Result<()>> + Send + Sync>;

    /// A hook after a publish batch.
    #[cfg(feature = "publish")]
    pub(crate) type PublishHook = Arc<
        dyn Fn(Context, Arc<engine_publish::PublishReport>) -> BoxFuture<Result<()>> + Send + Sync,
    >;

    /// A Rust migration step from a site's function.
    fn rust_step<F, Fut>(f: F) -> engine_db::migrate::DataFn
    where
        F: Fn(engine_db::migrate::DataContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let f = Arc::new(f);
        Arc::new(move |cx| -> engine_db::migrate::BoxFuture<Result<()>> {
            let f = f.clone();
            Box::pin(async move { f(cx).await })
        })
    }

    /// A seed function of the site (`App::seed`).
    pub(crate) type SeedFn = Arc<dyn Fn(SeedContext) -> SeedFuture + Send + Sync>;
    pub(crate) type SeedFuture = std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send>>;

    /// A factory of the site (`App::factory`).
    pub(crate) type FactoryFn = Arc<dyn Fn(FactoryContext) -> FactoryFuture + Send + Sync>;
    pub(crate) type FactoryFuture =
        std::pin::Pin<Box<dyn Future<Output = Result<serde_json::Value>> + Send>>;

    /// What a factory gets (see [`App::factory`]): the database, this
    /// factory's sequence number and the values the test set.
    pub struct FactoryContext {
        pub(crate) db: Db,
        pub(crate) seq: u64,
        pub(crate) values: serde_json::Map<String, serde_json::Value>,
    }

    impl FactoryContext {
        /// The site's database (the test's).
        pub fn db(&self) -> &Db {
            &self.db
        }

        /// The site's models (`App::model`): a factory that saves through
        /// them gets their validation, hooks and audit log.
        pub fn models(&self) -> engine_lifecycle::model::Models {
            engine_lifecycle::model::Models::new(self.db.clone())
        }

        /// 1 for the first row this factory builds in a test app, 2 for
        /// the next...: for values that must be unique (`user{n}@...`).
        pub fn seq(&self) -> u64 {
            self.seq
        }

        /// A value the test set (`.set(name, value)`), if any.
        pub fn get(&self, name: &str) -> Option<&serde_json::Value> {
            self.values.get(name)
        }

        /// Every value the test set.
        pub fn values(&self) -> &serde_json::Map<String, serde_json::Value> {
            &self.values
        }

        /// The text the test set for `name`, else `default` (given the
        /// sequence number).
        pub fn string(&self, name: &str, default: impl FnOnce(u64) -> String) -> String {
            match self.values.get(name) {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(v) if !v.is_null() => v.to_string(),
                _ => default(self.seq),
            }
        }

        /// The integer the test set for `name`, else `default`.
        pub fn int(&self, name: &str, default: i64) -> i64 {
            self.values
                .get(name)
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(default)
        }

        /// The boolean the test set for `name`, else `default`.
        pub fn bool(&self, name: &str, default: bool) -> bool {
            self.values
                .get(name)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(default)
        }
    }

    /// What a seed function gets.
    pub struct SeedContext {
        db: Db,
        site: std::path::PathBuf,
    }

    impl SeedContext {
        pub(crate) fn new(db: Db, site: &Path) -> SeedContext {
            SeedContext {
                db,
                site: site.to_path_buf(),
            }
        }

        /// The site's database (migrations applied).
        pub fn db(&self) -> &Db {
            &self.db
        }

        /// The site folder.
        pub fn site(&self) -> &Path {
            &self.site
        }

        /// The site's models (`App::model`), saved through the lifecycle.
        pub fn models(&self) -> engine_lifecycle::model::Models {
            engine_lifecycle::model::Models::new(self.db.clone())
        }
    }

    /// What an after hook gets (see [`App::after`]).
    #[derive(Clone)]
    pub struct AfterContext {
        db: Db,
    }

    impl AfterContext {
        /// The site's database (the change is committed).
        pub fn db(&self) -> &Db {
            &self.db
        }

        /// The site's models.
        pub fn models(&self) -> engine_lifecycle::model::Models {
            engine_lifecycle::model::Models::new(self.db.clone())
        }

        /// The consent records (`consent = "..."` on a form's checkbox):
        /// `cx.consents().given("newsletter", Who::Address(&to)).await?`.
        #[cfg(feature = "forms")]
        pub fn consents(&self) -> engine_forms::Consents {
            engine_forms::Consents::new(self.db.clone())
        }

        /// The job queue, for work that must not be lost or may be slow.
        #[cfg(feature = "jobs")]
        pub fn jobs(&self) -> engine_jobs::Jobs {
            engine_jobs::Jobs::new(self.db.clone())
        }
    }

    /// A hook after an accepted form post.
    #[cfg(feature = "forms")]
    pub(crate) type FormHook =
        Arc<dyn Fn(Context, FormSubmitted) -> BoxFuture<Result<()>> + Send + Sync>;

    /// A handler registered with [`App::route`].
    pub(crate) struct AppRoute {
        pub(crate) path: String,
        /// The methods it answers (`GET`, `POST`...; `*` for `any`), for
        /// `engine routes`.
        pub(crate) methods: Vec<&'static str>,
        pub(crate) router: MethodRouter<Context>,
    }

    /// The methods a method router answers. axum has no accessor for them;
    /// its `Debug` output names each method's endpoint (`None` when there
    /// is none) and, for `any`, an `Allow` header it skips, which the test
    /// below pins. `HEAD` is left out when `GET`
    /// is there (axum answers it from `GET`).
    fn methods(mr: &MethodRouter<Context>) -> Vec<&'static str> {
        const ALL: [(&str, &str); 9] = [
            ("get", "GET"),
            ("head", "HEAD"),
            ("post", "POST"),
            ("put", "PUT"),
            ("patch", "PATCH"),
            ("delete", "DELETE"),
            ("options", "OPTIONS"),
            ("trace", "TRACE"),
            ("connect", "CONNECT"),
        ];
        let dbg = format!("{mr:?}");
        // The method fields come before `fallback`.
        let fields = dbg.split(", fallback:").next().unwrap_or(&dbg);
        let has = |m: &str| {
            fields
                .split_once(&format!(" {m}: "))
                .is_some_and(|(_, rest)| !rest.starts_with("None"))
        };
        let found: Vec<&'static str> = ALL
            .iter()
            .filter(|(m, _)| has(m))
            .map(|(_, up)| *up)
            .collect();
        // `any(f)` is a fallback for every method, with no `Allow` header.
        if found.len() == ALL.len() || (found.is_empty() && dbg.contains("allow_header: Skip")) {
            return vec!["*"];
        }
        let get = found.contains(&"GET");
        found
            .into_iter()
            .filter(|m| !(get && *m == "HEAD"))
            .collect()
    }

    /// The site's handlers as (path, methods), in registration order.
    pub(crate) fn routes() -> Vec<(String, Vec<&'static str>)> {
        super::registry()
            .server
            .routes
            .iter()
            .map(|r| (r.path.clone(), r.methods.clone()))
            .collect()
    }

    /// The registrations that need the database.
    #[derive(Default)]
    pub(crate) struct Parts {
        pub(crate) routes: Vec<AppRoute>,
        pub(crate) queries: Arc<BTreeMap<String, NamedQuery>>,
        pub(crate) migrations: Vec<Migration>,
        /// What the app's own tables hold about people.
        pub(crate) personal: Vec<engine_db::privacy::Part>,
        /// `engine db seed`'s functions, in registration order.
        pub(crate) seeds: Vec<(String, SeedFn)>,
        /// Factories for tests (`App::factory`), by name.
        pub(crate) factories: Vec<(String, FactoryFn)>,
        #[cfg(feature = "jobs")]
        pub(crate) jobs: Vec<(String, JobFn)>,
        #[cfg(feature = "publish")]
        pub(crate) on_publish: Vec<PublishHook>,
        #[cfg(feature = "forms")]
        pub(crate) on_form: Vec<FormHook>,
        /// Tags (or `i:<kind>:*`) anyone may follow at `/_engine/live`.
        #[cfg(feature = "realtime")]
        pub(crate) live_public: Vec<String>,
        /// Validators, hooks and models (`App::validate`, `App::before`,
        /// `App::after`, `App::model`), attached to the site's pool.
        pub(crate) lifecycle: engine_lifecycle::Lifecycle,
    }

    impl App {
        /// An HTTP handler at `path` (axum's syntax: `/notes/{id}/`), for
        /// the methods of `handler` (`axum::routing::get(f)`,
        /// `post(f).delete(g)`...). Handlers take any axum extractor,
        /// and `State<Context>` for the engine (database, sessions,
        /// rendering, cache tags, jobs). Mounted by `serve` next to the
        /// engine's routes and tried before published files; the paths of
        /// the engine's own routes (`/_engine/`, `/admin`, `/account`,
        /// `/api/v1/`, `/media/`) are refused.
        ///
        /// A handler that changes data on an unsafe method and trusts the
        /// session cookie must check the request's origin
        /// ([`engine_core::serve::same_origin`]) or a CSRF token, as the
        /// engine's own forms do.
        ///
        /// ```
        /// use engine_cli::App;
        /// use engine_cli::app::{Context, HandlerResult, Page};
        /// use engine_cli::axum::extract::State;
        /// use engine_cli::axum::routing::get;
        ///
        /// async fn hello(State(cx): State<Context>) -> HandlerResult<Page> {
        ///     Ok(cx.render("hello.html", engine_cli::minijinja::context! {}).await?)
        /// }
        ///
        /// let app = App::new()
        ///     .route("/hello/", get(hello))
        ///     .route("/ping/", get(|| async { "pong" }));
        /// // `run()` in a site's `main`; a test installs the registrations.
        /// app.install().unwrap();
        /// // The engine's own paths are refused when the app runs.
        /// assert!(App::new().route("/admin/x/", get(|| async { "" })).install().is_err());
        /// ```
        pub fn route(mut self, path: &str, handler: MethodRouter<Context>) -> Self {
            if !path.starts_with('/') {
                self.errors
                    .push(format!("route `{path}`: paths start with `/`"));
            } else if let Some(r) = super::reserved_prefix(path) {
                self.errors.push(format!(
                    "route `{path}`: paths under `{r}` belong to the engine"
                ));
            } else if self.reg.server.routes.iter().any(|r| r.path == path) {
                self.errors.push(format!(
                    "route `{path}` is registered twice (give one `MethodRouter` all its methods)"
                ));
            }
            self.reg.server.routes.push(AppRoute {
                path: path.to_string(),
                methods: methods(&handler),
                router: handler,
            });
            self
        }

        /// A named SQL query for templates: `query("name", arg1, arg2...)`
        /// returns its rows as a list of maps (column name to value), the
        /// arguments bound as `$1`, `$2`... (integers as `bigint`, other
        /// numbers as `double precision`, strings as `text`, booleans,
        /// `none` as a text `NULL`, lists and maps as `jsonb`; cast in the
        /// SQL where a column needs another type: `$1::int`). One `SELECT`
        /// (or `WITH ... SELECT`), no trailing `;`. Prepared against the
        /// database when the site starts.
        ///
        /// `tags`: the cache tags a page using it depends on (`c:signups`
        /// for a table whose trigger feeds the change log as `signups`,
        /// see the docs), recorded on every call so published pages are
        /// re-rendered and cached fragments dropped when they change.
        pub fn query(mut self, name: &str, sql: &str, tags: &[&str]) -> Self {
            let valid = name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !valid {
                self.errors.push(format!(
                    "query `{name}`: names are lowercase letters, digits and `_`"
                ));
            }
            let body = sql.trim().trim_end_matches(';').trim();
            if body.is_empty() {
                self.errors.push(format!("query `{name}`: no SQL"));
            }
            let mut parsed = Vec::new();
            for t in tags {
                match t.parse::<CacheTag>() {
                    Ok(t) => parsed.push(t),
                    Err(e) => self.errors.push(format!("query `{name}`: {e}")),
                }
            }
            let queries = Arc::make_mut(&mut self.reg.server.queries);
            if queries.contains_key(name) {
                self.errors
                    .push(format!("query `{name}` is registered twice"));
            }
            queries.insert(
                name.to_string(),
                NamedQuery {
                    name: name.to_string(),
                    body: body.to_string(),
                    // One JSON object per row, in the query's order (a
                    // plain projection of the subquery keeps its order).
                    sql: format!("SELECT to_jsonb(q) FROM ({body}) AS q"),
                    tags: parsed,
                },
            );
            self
        }

        /// A seed function for `engine db seed`, run after the site's
        /// `seed/*.toml` and `seed/*.sql`, in registration order. Like the
        /// files, it must be safe to run again (`INSERT ... ON CONFLICT DO
        /// NOTHING`): seeds run whenever a developer wants data.
        pub fn seed<F, Fut>(mut self, name: &str, f: F) -> Self
        where
            F: Fn(SeedContext) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<()>> + Send + 'static,
        {
            if name.is_empty() {
                self.errors.push("seed: give it a name".into());
            } else if self.reg.server.seeds.iter().any(|(n, _)| n == name) {
                self.errors
                    .push(format!("seed `{name}` is registered twice"));
            }
            let f = Arc::new(f);
            self.reg.server.seeds.push((
                name.to_string(),
                Arc::new(move |cx| -> SeedFuture { Box::pin(f(cx)) }),
            ));
            self
        }

        /// A factory for tests: how to make a valid row of the site's own
        /// table `name` (or anything else a test needs made), with
        /// defaults, the test's overrides (`cx.get`, `cx.string`...) and a
        /// sequence number for unique values (`cx.seq()`). It returns the
        /// row as JSON (`RETURNING to_jsonb(t)`). Used by the test client:
        /// `app.factory("signup").set("email", "a@example.org").create()`
        /// (`engine_cli::testing`, which also makes items of every content
        /// type without a registration). A factory of a content type's
        /// name replaces the built-in one.
        ///
        /// ```
        /// use engine_cli::{App, engine_db, serde_json};
        ///
        /// let app = App::new().factory("signup", |cx| async move {
        ///     let email = cx.string("email", |n| format!("user{n}@example.org"));
        ///     let row: serde_json::Value = engine_db::query(
        ///         "INSERT INTO app_signups (email) VALUES ($1) RETURNING to_jsonb(app_signups)",
        ///     )
        ///     .bind(email)
        ///     .scalar(cx.db())
        ///     .await?;
        ///     Ok(row)
        /// });
        /// app.install().unwrap();
        /// ```
        pub fn factory<F, Fut>(mut self, name: &str, f: F) -> Self
        where
            F: Fn(FactoryContext) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<serde_json::Value>> + Send + 'static,
        {
            if name.is_empty() {
                self.errors.push("factory: give it a name".into());
            } else if self.reg.server.factories.iter().any(|(n, _)| n == name) {
                self.errors
                    .push(format!("factory `{name}` is registered twice"));
            }
            let f = Arc::new(f);
            self.reg.server.factories.push((
                name.to_string(),
                Arc::new(move |cx| -> FactoryFuture { Box::pin(f(cx)) }),
            ));
            self
        }

        /// Say what the app's own tables hold about a person, for exports
        /// and erasures (docs: "Privacy"). A table nobody describes is named
        /// in the report instead.
        pub fn personal_data(mut self, part: engine_db::privacy::Part) -> Self {
            self.reg.server.personal.push(part);
            self
        }

        /// A migration embedded in the site crate (`include_str!`), named
        /// like a migration file without `.sql` (`0001_create_signups`)
        /// and recorded as `app/<name>`. Applied by `migrate` after the
        /// engine's migrations and before the site folder's own
        /// (`migrations/postgres/`, which keep working as before). The
        /// SQL may end with a `-- migrate:down` part (what `migrate
        /// rollback` runs) and start with `-- migrate:data` or `-- migrate:batch
        /// table=... key=... size=...` for a data migration.
        pub fn migration(mut self, name: &str, sql: &str) -> Self {
            if !engine_db::migrate::valid_file_name(&format!("{name}.sql")) {
                self.errors.push(format!(
                    "migration `{name}`: names are like `0001_create_things` (four digits, `_`, \
                     lowercase words)"
                ));
                return self;
            }
            // Only valid names are stored: `app/NNNN_...`.
            if self
                .reg
                .server
                .migrations
                .iter()
                .any(|m| m.id.get(4..8) == name.get(..4))
            {
                self.errors.push(format!(
                    "migration `{name}`: another app migration has the number {}",
                    &name[..4]
                ));
            }
            match Migration::parse(format!("app/{name}"), sql) {
                Ok(m) => self.reg.server.migrations.push(m),
                Err(e) => self.errors.push(format!("{e:#}")),
            }
            // Applied in number order with the Rust ones.
            self.reg.server.migrations.sort_by(|a, b| a.id.cmp(&b.id));
            self
        }

        /// A data migration in Rust, recorded as `app/<name>` in the same
        /// numbered history as [`App::migration`] (names like
        /// `0003_backfill_slugs`): run once by `migrate`, in a transaction
        /// with its record ([`engine_db::migrate::DataContext::tx`]), or in
        /// batches of a large table, each committed with its progress so an
        /// interrupted run resumes ([`engine_db::migrate::DataContext::batches`]).
        /// Without a down step `migrate rollback` refuses it; see
        /// [`App::data_migration_with_down`].
        ///
        /// ```
        /// use engine_cli::{App, engine_db};
        ///
        /// let app = App::new().data_migration("0002_lowercase_emails", |cx| async move {
        ///     engine_db::query("UPDATE app_signups SET email = lower(email)")
        ///         .execute(&mut *cx.tx().await)
        ///         .await?;
        ///     Ok(())
        /// });
        /// app.install().unwrap();
        /// ```
        pub fn data_migration<F, Fut>(self, name: &str, up: F) -> Self
        where
            F: Fn(engine_db::migrate::DataContext) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<()>> + Send + 'static,
        {
            self.data_migration_inner(name, rust_step(up), None)
        }

        /// [`App::data_migration`] with a down step for `migrate rollback`.
        pub fn data_migration_with_down<F, Fut, G, Gut>(self, name: &str, up: F, down: G) -> Self
        where
            F: Fn(engine_db::migrate::DataContext) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<()>> + Send + 'static,
            G: Fn(engine_db::migrate::DataContext) -> Gut + Send + Sync + 'static,
            Gut: Future<Output = Result<()>> + Send + 'static,
        {
            self.data_migration_inner(name, rust_step(up), Some(rust_step(down)))
        }

        fn data_migration_inner(
            mut self,
            name: &str,
            up: engine_db::migrate::DataFn,
            down: Option<engine_db::migrate::DataFn>,
        ) -> Self {
            if !engine_db::migrate::valid_file_name(&format!("{name}.sql")) {
                self.errors.push(format!(
                    "data migration `{name}`: names are like `0003_backfill_things` (four \
                     digits, `_`, lowercase words)"
                ));
                return self;
            }
            if self
                .reg
                .server
                .migrations
                .iter()
                .any(|m| m.id.get(4..8) == name.get(..4))
            {
                self.errors.push(format!(
                    "data migration `{name}`: another app migration has the number {}",
                    &name[..4]
                ));
            }
            let mut m = Migration::rust(format!("app/{name}"), up);
            if let Some(d) = down {
                m = m.with_down(engine_db::migrate::Step::Rust(d));
            }
            self.reg.server.migrations.push(m);
            // Applied in number order with the SQL ones.
            self.reg.server.migrations.sort_by(|a, b| a.id.cmp(&b.id));
            self
        }

        /// A validator of a content type or model (`*`: all of them), run
        /// on every create and update wherever it comes from (admin, API,
        /// console, `engine content`, seeds, fixtures, factories, the
        /// site's own code), after the field rules of the type file or
        /// model and the before hooks, with the record as it will be saved.
        /// Errors it adds are shown on their field in the admin (`_`: at
        /// the top) and returned per field by the API; nothing is saved.
        ///
        /// ```
        /// use engine_cli::App;
        ///
        /// App::new().validate("event", |r, errors| {
        ///     if r.text("title").is_some_and(|t| t.contains("TODO")) {
        ///         errors.push("title", "still says TODO");
        ///     }
        /// })
        /// .install()
        /// .unwrap();
        /// ```
        pub fn validate<F>(mut self, ty: &str, f: F) -> Self
        where
            F: Fn(&engine_lifecycle::Record<'_>, &mut engine_lifecycle::FieldErrors)
                + Send
                + Sync
                + 'static,
        {
            self.reg.server.lifecycle.validate(ty, Arc::new(f));
            self
        }

        /// A hook before `actions` on a content type or model (`*`: all),
        /// inside the save's transaction: it gets the [`Change`] (values as
        /// they will be saved, the row before, the transaction) and returns
        /// it, possibly with values changed ([`Change::set`], checked
        /// again with the field's rules), or refuses the save with a field
        /// error ([`Change::reject`]). Hooks run in registration order; the
        /// first error stops the save and rolls everything back. A type
        /// with no hook for an action pays nothing for this.
        ///
        /// [`Change`]: engine_lifecycle::Change
        /// [`Change::set`]: engine_lifecycle::Change::set
        /// [`Change::reject`]: engine_lifecycle::Change::reject
        ///
        /// ```
        /// use engine_cli::App;
        /// use engine_cli::lifecycle::Action;
        ///
        /// App::new().before("note", &[Action::Create, Action::Update], |mut ch| async move {
        ///     if let Some(t) = ch.text("title").map(str::trim).map(str::to_string) {
        ///         ch.set("title", t);
        ///     }
        ///     if ch.text("title") == Some("forbidden") {
        ///         return Err(ch.reject("title", "is not allowed"));
        ///     }
        ///     Ok(ch)
        /// })
        /// .install()
        /// .unwrap();
        /// ```
        pub fn before<F, Fut>(
            mut self,
            ty: &str,
            actions: &[engine_lifecycle::Action],
            f: F,
        ) -> Self
        where
            F: Fn(engine_lifecycle::Change) -> Fut + Send + Sync + 'static,
            Fut: Future<
                    Output = std::result::Result<
                        engine_lifecycle::Change,
                        engine_lifecycle::HookError,
                    >,
                > + Send
                + 'static,
        {
            if actions.is_empty() {
                self.errors
                    .push(format!("before hook on `{ty}`: name at least one action"));
            }
            let f = Arc::new(f);
            self.reg.server.lifecycle.before(
                ty,
                actions,
                Arc::new(move |ch| {
                    let f = f.clone();
                    Box::pin(async move { f(ch).await })
                }),
            );
            self
        }

        /// A hook after `actions` on a content type or model (`*`: all)
        /// were committed, in registration order, with the
        /// [`engine_lifecycle::Event`] (the row before and after, who, the
        /// action). It runs in the process that saved, before the save
        /// returns; an error is printed and the save stands. Work that must
        /// not be lost (or is slow) belongs in a job: queue one here, or
        /// use [`App::after_job`], which queues it in the save's own
        /// transaction.
        pub fn after<F, Fut>(mut self, ty: &str, actions: &[engine_lifecycle::Action], f: F) -> Self
        where
            F: Fn(AfterContext, Arc<engine_lifecycle::Event>) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<()>> + Send + 'static,
        {
            if actions.is_empty() {
                self.errors
                    .push(format!("after hook on `{ty}`: name at least one action"));
            }
            let f = Arc::new(f);
            self.reg.server.lifecycle.after(
                ty,
                actions,
                Arc::new(move |db, ev| {
                    let f = f.clone();
                    Box::pin(async move { f(AfterContext { db }, ev).await })
                }),
            );
            self
        }

        /// After `actions` on a content type or model (`*`: all), queue a
        /// job of `kind` (registered with [`App::job`]) in the save's own
        /// transaction, with the event as its payload (`{"event":
        /// "content.note.publish", "object": ..., "data": ..., "changes":
        /// ...}`, secrets redacted): committed with the change, never
        /// lost, retried by the queue.
        #[cfg(feature = "jobs")]
        pub fn after_job(
            mut self,
            ty: &str,
            actions: &[engine_lifecycle::Action],
            kind: &str,
        ) -> Self {
            if !engine_jobs::valid_kind(kind) {
                self.errors
                    .push(format!("after_job `{kind}`: not a job kind"));
            }
            let (ty, actions, kind) = (ty.to_string(), actions.to_vec(), kind.to_string());
            self.reg.server.lifecycle.sink(Arc::new(move |tx, ev| {
                let wanted = (ty == "*" || ty == ev.object_type) && actions.contains(&ev.action);
                let kind = kind.clone();
                Box::pin(async move {
                    if wanted {
                        engine_jobs::Jobs::enqueue_in(
                            tx,
                            &kind,
                            engine_webhooks::body(ev),
                            &engine_jobs::Enqueue::default(),
                        )
                        .await?;
                    }
                    Ok(())
                })
            }));
            self
        }

        /// An app model: rows of the site crate's own `table` saved through
        /// the lifecycle with [`engine_lifecycle::model::Models`]
        /// (`cx.models().create("signup", json!({...}), &actor)`): its
        /// field rules, hooks, validators, the audit log and webhooks
        /// (`model.<name>.<action>`), as for content items.
        ///
        /// ```
        /// use engine_cli::App;
        /// use engine_cli::lifecycle::{Rules, model::Model};
        ///
        /// App::new().model(
        ///     Model::new("signup", "app_signups")
        ///         .field("email", Rules::new().required().max_length(200).unique()),
        /// )
        /// .install()
        /// .unwrap();
        /// ```
        pub fn model(mut self, m: engine_lifecycle::model::Model) -> Self {
            if let Err(e) = m.well_formed() {
                self.errors.push(e);
            } else if self.reg.server.lifecycle.find_model(&m.name).is_some() {
                self.errors
                    .push(format!("model `{}` is registered twice", m.name));
            }
            self.reg.server.lifecycle.model(m);
            self
        }

        /// A handler for jobs of `kind` on the engine's queue (PostgreSQL,
        /// `SKIP LOCKED`; retries with backoff, dead after the last
        /// attempt). Queue them with [`Context::enqueue`] or
        /// [`engine_jobs::Jobs`]; they run in `serve`'s workers and in
        /// `jobs work`. Kinds are `[a-z][a-z0-9_.-]*`; `engine.`, `mail.`
        /// and `payments.` belong to the engine.
        #[cfg(feature = "jobs")]
        pub fn job<F, Fut>(mut self, kind: &str, handler: F) -> Self
        where
            F: Fn(JobContext) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<()>> + Send + 'static,
        {
            if !engine_jobs::valid_kind(kind) {
                self.errors.push(format!(
                    "job `{kind}`: kinds are `[a-z][a-z0-9_.-]`, at most 64 characters"
                ));
            } else if RESERVED_JOBS.iter().any(|r| kind.starts_with(r)) {
                self.errors
                    .push(format!("job `{kind}`: that prefix belongs to the engine"));
            } else if self.reg.server.jobs.iter().any(|(k, _)| k == kind) {
                self.errors
                    .push(format!("job `{kind}` is registered twice"));
            }
            let handler = Arc::new(handler);
            self.reg.server.jobs.push((
                kind.to_string(),
                Arc::new(move |cx| {
                    let h = handler.clone();
                    Box::pin(async move { h(cx).await })
                }),
            ));
            self
        }

        /// A hook called by `serve` after each publish batch that did
        /// something: content saved in the admin, the API or the command
        /// line, or any row of a table whose trigger feeds the change log,
        /// was published (the report lists the tags that changed and the
        /// pages re-rendered or removed). Hooks run one batch at a time,
        /// in order, off the publish path (a slow hook delays no page);
        /// an error is logged.
        #[cfg(feature = "publish")]
        pub fn on_publish<F, Fut>(mut self, hook: F) -> Self
        where
            F: Fn(Context, Arc<engine_publish::PublishReport>) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<()>> + Send + 'static,
        {
            let hook = Arc::new(hook);
            self.reg.server.on_publish.push(Arc::new(move |cx, r| {
                let h = hook.clone();
                Box::pin(async move { h(cx, r).await })
            }));
            self
        }

        /// Cache tags of the site's own data that anyone may follow at
        /// the engine's live endpoint (`/_engine/live`, the
        /// `live_region` component): `c:signups`, or `i:note:*` for every
        /// item of a kind. The engine allows only its content types' tags
        /// there by default; a tag of personal or private data must not be
        /// declared here; serve it from a handler that checks the visitor
        /// ([`Context::live`]).
        #[cfg(feature = "realtime")]
        pub fn live_public(mut self, patterns: &[&str]) -> Self {
            for p in patterns {
                let ok = match p.strip_suffix(":*") {
                    Some(prefix) => prefix
                        .strip_prefix("i:")
                        .is_some_and(|k| !k.is_empty() && !k.contains(':')),
                    None => p.parse::<CacheTag>().is_ok(),
                };
                if ok {
                    self.reg.server.live_public.push(p.to_string());
                } else {
                    self.errors.push(format!(
                        "live_public `{p}`: expected a cache tag (c:<kind>, i:<kind>:<id>, \
                         s:<name>) or i:<kind>:*"
                    ));
                }
            }
            self
        }

        /// A hook called after a form post was accepted and stored (after
        /// the engine's receipt and notification mail were queued), also
        /// for a post that waited in the spool while the database was
        /// unavailable, when it is written. An error is logged; the
        /// visitor's answer does not change. Delivery is at least once: do
        /// slow or retryable work in a job.
        #[cfg(feature = "forms")]
        pub fn on_form_submitted<F, Fut>(mut self, hook: F) -> Self
        where
            F: Fn(Context, FormSubmitted) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<()>> + Send + 'static,
        {
            let hook = Arc::new(hook);
            self.reg.server.on_form.push(Arc::new(move |cx, s| {
                let h = hook.clone();
                Box::pin(async move { h(cx, s).await })
            }));
            self
        }
    }

    /// An accepted form post (see [`App::on_form_submitted`]).
    #[cfg(feature = "forms")]
    #[derive(Debug, Clone)]
    pub struct FormSubmitted {
        /// The form's name (`forms/<name>.toml`, or the admin's).
        pub form: String,
        /// The stored submission's id.
        pub id: i64,
        /// The validated fields.
        pub data: serde_json::Value,
        /// The signed-in visitor who sent it.
        pub user_id: Option<i64>,
    }

    /// What a site's job handler gets.
    #[cfg(feature = "jobs")]
    #[derive(Clone)]
    pub struct JobContext {
        /// The job (id, kind, payload, attempt).
        pub job: engine_jobs::JobContext,
        /// The site's database.
        pub db: Db,
        /// The queue, to queue follow-up jobs.
        pub jobs: engine_jobs::Jobs,
        /// Email through the job queue (when `[mail]` and an SMTP server
        /// are configured).
        #[cfg(feature = "mail")]
        pub mailer: Option<engine_mail::Mailer>,
    }

    #[cfg(feature = "jobs")]
    impl JobContext {
        /// The site's models (`App::model`).
        pub fn models(&self) -> engine_lifecycle::model::Models {
            engine_lifecycle::model::Models::new(self.db.clone())
        }

        /// The consent records (`consent = "..."` on a form's checkbox):
        /// `cx.consents().given("newsletter", Who::Address(&to)).await?`.
        #[cfg(feature = "forms")]
        pub fn consents(&self) -> engine_forms::Consents {
            engine_forms::Consents::new(self.db.clone())
        }

        /// Who this job's changes are by, for the audit log: the job's kind.
        pub fn actor(&self) -> engine_lifecycle::Actor {
            engine_lifecycle::Actor::job(&self.job.kind)
        }
    }

    #[cfg(all(feature = "jobs", feature = "realtime"))]
    impl JobContext {
        /// Send an event to the live regions and streams following `tags`
        /// in every serving engine process (see [`Context::notify`]).
        pub async fn notify(
            &self,
            tags: &[&str],
            payload: Option<serde_json::Value>,
        ) -> Result<()> {
            engine_realtime::notify(&self.db, tags, payload).await
        }
    }

    /// Register the site's job handlers next to the engine's.
    #[cfg(feature = "jobs")]
    pub(crate) fn register_jobs(
        handlers: &mut engine_jobs::Handlers,
        db: &Db,
        #[cfg(feature = "mail")] mailer: Option<&engine_mail::Mailer>,
    ) {
        for (kind, f) in &super::registry().server.jobs {
            let f = f.clone();
            let db = db.clone();
            let jobs = engine_jobs::Jobs::new(db.clone());
            #[cfg(feature = "mail")]
            let mailer = mailer.cloned();
            handlers.register(kind, move |job| {
                f(JobContext {
                    job,
                    db: db.clone(),
                    jobs: jobs.clone(),
                    // Asked per job: a capture (the test client's) may be
                    // set after the handlers are registered.
                    #[cfg(feature = "mail")]
                    mailer: mailer.clone().filter(|m| m.configured()),
                })
            });
        }
    }

    // ----- handlers ---------------------------------------------------------

    /// What the site's handlers and hooks get from the engine: the
    /// database, sessions, rendering through the site's templates, cache
    /// tags and the job queue. Cheap to clone (`State<Context>` in a
    /// handler).
    #[derive(Clone)]
    pub struct Context(Arc<Inner>);

    struct Inner {
        db: Db,
        flags: engine_lifecycle::flags::Flags,
        credentials: engine_lifecycle::credentials::Credentials,
        site: std::path::PathBuf,
        public_url: String,
        current: CurrentRenderer,
        /// Renders at once: as many as the pool has connections (each
        /// holds one), like `request` pages.
        renders: Arc<tokio::sync::Semaphore>,
        #[cfg(feature = "auth")]
        auth: engine_auth::Auth,
        #[cfg(feature = "jobs")]
        jobs: engine_jobs::Jobs,
        #[cfg(feature = "mail")]
        mailer: Option<engine_mail::Mailer>,
        #[cfg(feature = "realtime")]
        live: engine_realtime::Hub,
    }

    /// The parts `serve` builds a [`Context`] from.
    pub(crate) struct ContextParts {
        pub db: Db,
        pub flags: engine_lifecycle::flags::Flags,
        pub credentials: engine_lifecycle::credentials::Credentials,
        pub site: std::path::PathBuf,
        pub public_url: String,
        pub current: CurrentRenderer,
        #[cfg(feature = "auth")]
        pub auth: engine_auth::Auth,
        #[cfg(feature = "mail")]
        pub mailer: Option<engine_mail::Mailer>,
        #[cfg(feature = "realtime")]
        pub live: engine_realtime::Hub,
    }

    /// A signed-in visitor.
    #[cfg(feature = "auth")]
    pub type Session = engine_auth::Session;

    impl Context {
        pub(crate) fn new(p: ContextParts) -> Context {
            let renders = Arc::new(tokio::sync::Semaphore::new(
                p.db.max_connections().max(1) as usize
            ));
            Context(Arc::new(Inner {
                #[cfg(feature = "jobs")]
                jobs: engine_jobs::Jobs::new(p.db.clone()),
                db: p.db,
                flags: p.flags,
                credentials: p.credentials,
                site: p.site,
                public_url: p.public_url,
                current: p.current,
                renders,
                #[cfg(feature = "auth")]
                auth: p.auth,
                #[cfg(feature = "mail")]
                mailer: p.mailer,
                #[cfg(feature = "realtime")]
                live: p.live,
            }))
        }

        /// The site's database (the pool; health, outages and the sleeping
        /// database handled as for the engine's own queries).
        pub fn db(&self) -> &Db {
            &self.0.db
        }

        /// The site's models (`App::model`), saved through the lifecycle
        /// (rules, hooks, the audit log, webhooks).
        pub fn models(&self) -> engine_lifecycle::model::Models {
            engine_lifecycle::model::Models::new(self.0.db.clone())
        }

        /// The site folder.
        pub fn site(&self) -> &Path {
            &self.0.site
        }

        /// The site's feature flags (`engine flags`, the control panel):
        /// `cx.flags().is_on("new-checkout")` reads memory, no query.
        pub fn flags(&self) -> &engine_lifecycle::flags::Flags {
            &self.0.flags
        }

        /// The site's credentials (`engine credentials edit`), decrypted at
        /// start: `cx.credentials().get("stripe.key")`. Values print as
        /// `***`; `expose()` hands one to the service it is for.
        pub fn credentials(&self) -> &engine_lifecycle::credentials::Credentials {
            &self.0.credentials
        }

        /// The site's public address (`ENGINE_PUBLIC_URL`, else `[site]
        /// base_url`).
        pub fn public_url(&self) -> &str {
            &self.0.public_url
        }

        /// The signed-in visitor of a request, if any (two-factor sign-in
        /// complete).
        #[cfg(feature = "auth")]
        pub async fn session(&self, headers: &axum::http::HeaderMap) -> Option<Session> {
            self.0.auth.signed_in(headers).await
        }

        /// Accounts: users, roles, sessions.
        #[cfg(feature = "auth")]
        pub fn auth(&self) -> &engine_auth::Auth {
            &self.0.auth
        }

        /// Render the site template `name` (in `templates/`, with the
        /// site's layout, components and template functions) with the site
        /// globals plus `ctx`. Its queries share one connection; the cache
        /// tags it recorded come back with the page.
        pub async fn render(&self, name: &str, ctx: Value) -> Result<Page> {
            let r = (self.0.current)();
            let db = self.0.db.clone();
            let name = name.to_string();
            let _permit = self.0.renders.acquire().await?;
            let (html, tags) = tokio::task::spawn_blocking(engine_core::dev::carry(move || {
                db.pinned(|| r.render_template(&name, &ctx))
            }))
            .await??;
            Ok(Page {
                html,
                tags: tags.iter().map(ToString::to_string).collect(),
            })
        }

        /// Drop the cached fragments and request-page ETags that recorded
        /// any of `tags` (`c:signups`, `i:signups:3`; `*` for all), after a
        /// change the change log does not carry. Changes to tables with the
        /// change-log trigger need no call: the publish listener does it.
        /// With `realtime`, live regions following the tags (here and in
        /// the other engine processes, which drop theirs too) fetch their
        /// content again.
        pub fn evict(&self, tags: &[&str]) {
            let tags: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
            if let Some(c) = (self.0.current)().fragments() {
                c.evict(&tags);
            }
            #[cfg(feature = "realtime")]
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let (live, db) = (self.0.live.clone(), self.0.db.clone());
                let all = tags.iter().any(|t| t == "*");
                let tags: Vec<String> = tags
                    .into_iter()
                    .filter(|t| t.parse::<CacheTag>().is_ok())
                    .collect();
                rt.spawn(async move {
                    let r = if all {
                        live.reset(&db).await
                    } else {
                        live.change(&db, &tags).await
                    };
                    if let Err(e) = r {
                        eprintln!("live: telling subscribers of an eviction: {e:#}");
                    }
                });
            }
        }

        /// Send an event to everyone following `tags` (live regions and
        /// [`Context::live`] streams), in this and every other engine
        /// process (through PostgreSQL `NOTIFY`). Regions following the
        /// tags fetch their content again; `payload` (JSON, at most 4 KiB)
        /// reaches every subscriber of the tags as it is (the
        /// `hammerwright:live` event's `detail.payload`), so nothing
        /// private goes to a tag anyone may follow.
        #[cfg(feature = "realtime")]
        pub async fn notify(
            &self,
            tags: &[&str],
            payload: Option<serde_json::Value>,
        ) -> Result<()> {
            self.0.live.message(&self.0.db, tags, payload).await
        }

        /// An event stream (server-sent events) of `tags` for this request,
        /// for a handler that has checked the visitor may follow them: the
        /// way to stream tags that are not public (a signed-in user's own
        /// `i:inbox:<id>`). A `live_region` with `endpoint` set to this
        /// handler's path uses it; the handler chooses the tags itself
        /// (never trust the `tags` the page's script sends). `query` is the
        /// request's raw query string, for the client's last event id
        /// (`Last-Event-ID` is read from `headers` first). `503` when the
        /// subscriber limit is reached.
        #[cfg(feature = "realtime")]
        pub fn live(
            &self,
            tags: &[&str],
            headers: &axum::http::HeaderMap,
            query: Option<&str>,
        ) -> Response {
            self.0.live.stream(tags, headers, query)
        }

        /// The process's live-region hub (subscribers, counters).
        #[cfg(feature = "realtime")]
        pub fn live_hub(&self) -> &engine_realtime::Hub {
            &self.0.live
        }

        /// Queue a job (see [`App::job`]).
        #[cfg(feature = "jobs")]
        pub async fn enqueue(&self, kind: &str, payload: serde_json::Value) -> Result<i64> {
            self.0.jobs.enqueue(kind, payload).await
        }

        /// The job queue.
        #[cfg(feature = "jobs")]
        pub fn jobs(&self) -> &engine_jobs::Jobs {
            &self.0.jobs
        }

        /// Email through the job queue (when `[mail]` and an SMTP server
        /// are configured).
        #[cfg(feature = "mail")]
        pub fn mailer(&self) -> Option<&engine_mail::Mailer> {
            self.0.mailer.as_ref().filter(|m| m.configured())
        }

        /// Run a named query (see [`App::query`]): one JSON object per row.
        pub async fn query(&self, name: &str, args: Vec<Arg>) -> Result<Vec<serde_json::Value>> {
            let q = super::registry()
                .server
                .queries
                .get(name)
                .with_context(|| format!("no query named `{name}`"))?;
            q.run(&self.0.db, args).await
        }
    }

    /// A page rendered by [`Context::render`]. As a response: `200`,
    /// HTML, `Cache-Control: private, no-store, no-transform` (set your own headers on
    /// `html` otherwise).
    #[derive(Debug, Clone)]
    pub struct Page {
        pub html: String,
        /// The cache tags its render recorded.
        pub tags: Vec<String>,
    }

    impl IntoResponse for Page {
        fn into_response(self) -> Response {
            (
                [
                    (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
                    (
                        axum::http::header::CACHE_CONTROL,
                        engine_core::serve::PRIVATE,
                    ),
                ],
                self.html,
            )
                .into_response()
        }
    }

    /// An error from a handler, for `?`: logged with its chain, answered
    /// with a bare `500` (no detail to the visitor), or `503` with
    /// `Retry-After` when the database was unavailable.
    #[derive(Debug)]
    pub struct Error(pub anyhow::Error);

    impl<E: Into<anyhow::Error>> From<E> for Error {
        fn from(e: E) -> Self {
            Error(e.into())
        }
    }

    impl IntoResponse for Error {
        fn into_response(self) -> Response {
            if engine_db::health::is_unavailable_any(&self.0) {
                return engine_core::serve::unavailable(engine_core::serve::UNAVAILABLE_PAGE);
            }
            eprintln!("handler: {:#}", self.0);
            let mut r = (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/plain; charset=utf-8",
                )],
                "Something went wrong.\n",
            )
                .into_response();
            // For `engine dev`'s error page only (never sent; nothing kept
            // under `engine serve`).
            engine_core::dev::attach_error(&mut r, self.0);
            r
        }
    }

    /// What a handler returns with `?` inside: `Result<impl IntoResponse>`.
    pub type HandlerResult<T> = std::result::Result<T, Error>;

    /// The site's routes on one router, with the engine's [`Context`].
    /// `None` when the site registered none.
    pub(crate) fn router(cx: &Context) -> Option<axum::Router> {
        let routes = &super::registry().server.routes;
        if routes.is_empty() {
            return None;
        }
        let mut r = axum::Router::new();
        for route in routes {
            r = r.route(&route.path, route.router.clone());
        }
        Some(r.with_state(cx.clone()))
    }

    /// Run the site's publish hooks on every report of `publisher`, in a
    /// task of their own (none when there are no hooks).
    #[cfg(feature = "publish")]
    pub(crate) fn spawn_publish_hooks(
        publisher: &engine_publish::Publisher,
        cx: &Context,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let hooks = &super::registry().server.on_publish;
        if hooks.is_empty() {
            return None;
        }
        let mut reports = publisher.subscribe();
        let cx = cx.clone();
        Some(tokio::spawn(async move {
            loop {
                let r = match reports.recv().await {
                    Ok(r) => Arc::new(r),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        eprintln!("on_publish: {n} batch report(s) skipped (hooks too slow)");
                        continue;
                    }
                    Err(_) => break,
                };
                for h in &super::registry().server.on_publish {
                    if let Err(e) = h(cx.clone(), r.clone()).await {
                        eprintln!("on_publish hook: {e:#}");
                    }
                }
            }
        }))
    }

    /// Run the site's form hooks for one accepted post.
    #[cfg(feature = "forms")]
    pub(crate) async fn form_submitted(cx: &Context, sub: &engine_forms::Submission) {
        for h in &super::registry().server.on_form {
            let s = FormSubmitted {
                form: sub.form.clone(),
                id: sub.id,
                data: sub.data.clone(),
                user_id: sub.user_id,
            };
            if let Err(e) = h(cx.clone(), s).await {
                eprintln!("on_form_submitted hook ({}): {e:#}", sub.form);
            }
        }
    }

    /// The tag patterns the site declared public for live regions.
    #[cfg(feature = "realtime")]
    pub(crate) fn live_public() -> Vec<String> {
        super::registry().server.live_public.clone()
    }

    /// Whether the site registered anything `serve` needs a database for.
    pub(crate) fn needs_database() -> bool {
        let p = &super::registry().server;
        !p.routes.is_empty() || !p.queries.is_empty()
    }

    // ----- named queries ----------------------------------------------------

    /// A query registered with [`App::query`].
    #[derive(Debug, Clone)]
    pub(crate) struct NamedQuery {
        name: String,
        /// As registered (for the console's `\queries`).
        body: String,
        /// Wrapped: one `jsonb` per row.
        sql: String,
        tags: Vec<CacheTag>,
    }

    impl NamedQuery {
        async fn run(&self, db: &Db, args: Vec<Arg>) -> Result<Vec<serde_json::Value>> {
            let mut q = engine_db::sql::query(self.sql.as_str());
            if engine_core::dev::enabled() {
                q = q.named(format!("App::query(\"{}\")", self.name));
            }
            for a in args {
                q = q.bind(a);
            }
            q.scalars::<serde_json::Value>(db)
                .await
                .with_context(|| format!("query `{}`", self.name))
        }
    }

    /// The named queries as (name, SQL), for the console.
    pub(crate) fn query_names() -> Vec<(String, String)> {
        super::registry()
            .server
            .queries
            .values()
            .map(|q| (q.name.clone(), q.body.clone()))
            .collect()
    }

    /// Run a named query (the console's `\query`); `read_only` in a
    /// `READ ONLY` transaction that is rolled back.
    pub(crate) async fn run_named(
        db: &Db,
        name: &str,
        args: Vec<Arg>,
        read_only: bool,
    ) -> Result<Vec<serde_json::Value>> {
        let q = super::registry().server.queries.get(name).with_context(|| {
            format!("no query named `{name}` (\\queries lists them; an app crate registers them with App::query)")
        })?;
        if !read_only {
            return q.run(db, args).await;
        }
        let mut tx = db.begin().await?;
        engine_db::query("SET TRANSACTION READ ONLY")
            .execute(&mut tx)
            .await?;
        let mut sq = engine_db::sql::query(q.sql.as_str()).named(format!("App::query(\"{name}\")"));
        for a in args {
            sq = sq.bind(a);
        }
        let rows = sq
            .scalars::<serde_json::Value>(&mut tx)
            .await
            .with_context(|| format!("query `{name}`"))?;
        drop(tx);
        Ok(rows)
    }

    /// A template value as a bound argument.
    fn arg(v: &Value) -> Arg {
        match v.kind() {
            ValueKind::Undefined | ValueKind::None => Arg::Text(None),
            ValueKind::Bool => Arg::Bool(Some(v.is_true())),
            ValueKind::Number => match i64::try_from(v.clone()) {
                Ok(i) => Arg::I64(Some(i)),
                Err(_) => Arg::F64(f64::try_from(v.clone()).ok()),
            },
            ValueKind::String => Arg::Text(v.as_str().map(str::to_string)),
            _ => Arg::Json(serde_json::to_value(v).ok()),
        }
    }

    /// Prepare every named query against the database (a typo or a
    /// missing table fails the start with the query's name).
    pub(crate) async fn check_queries(db: &Db) -> Result<()> {
        for q in super::registry().server.queries.values() {
            engine_db::sql::check(db, &q.sql)
                .await
                .with_context(|| format!("named query `{}` does not prepare", q.name))?;
        }
        Ok(())
    }

    /// `query(name, args...)` in templates, when the site registered
    /// queries.
    pub(crate) fn query_extension(
        db: &Db,
        rt: &tokio::runtime::Handle,
    ) -> Option<Arc<dyn SiteExtension>> {
        let queries = super::registry().server.queries.clone();
        if queries.is_empty() {
            return None;
        }
        Some(Arc::new(QueryExtension {
            queries,
            db: db.clone(),
            rt: rt.clone(),
            memo: Arc::default(),
        }))
    }

    type Memo = HashMap<(String, String), Value>;

    #[derive(Clone)]
    struct QueryExtension {
        queries: Arc<BTreeMap<String, NamedQuery>>,
        db: Db,
        rt: tokio::runtime::Handle,
        /// During a whole-site render: each (query, arguments) run once.
        memo: Arc<Mutex<Option<Memo>>>,
    }

    impl QueryExtension {
        fn call(&self, name: &str, args: &[Value]) -> Result<Value, minijinja::Error> {
            let q = self.queries.get(name).ok_or_else(|| {
                minijinja::Error::new(
                    minijinja::ErrorKind::InvalidOperation,
                    format!("query(): no query named `{name}` (see App::query)"),
                )
            })?;
            for t in &q.tags {
                tags::record(t.clone());
            }
            let key = (name.to_string(), format!("{args:?}"));
            if let Some(v) = self
                .memo
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .and_then(|m| m.get(&key))
            {
                return Ok(v.clone());
            }
            let rows = self
                .rt
                .block_on(q.run(&self.db, args.iter().map(arg).collect()))
                .map_err(|e| engine_core::templates::fn_error_in(&format!("query({name})"), e))?;
            let v = Value::from_serialize(&rows);
            if let Some(m) = self.memo.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
                m.insert(key, v.clone());
            }
            Ok(v)
        }
    }

    impl SiteExtension for QueryExtension {
        fn extend_env(&self, env: &mut minijinja::Environment<'static>) {
            let me = self.clone();
            env.add_function("query", move |name: String, args: Rest<Value>| {
                me.call(&name, &args)
            });
        }

        fn begin_bulk(&self) -> Result<()> {
            *self.memo.lock().unwrap_or_else(|p| p.into_inner()) = Some(HashMap::new());
            Ok(())
        }

        fn end_bulk(&self) {
            *self.memo.lock().unwrap_or_else(|p| p.into_inner()) = None;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn errors(app: App) -> Vec<String> {
            app.errors
        }

        #[test]
        fn reserved_and_invalid_registrations_are_refused() {
            let h = || axum::routing::get(|| async { "x" });
            let e = errors(
                App::new()
                    .route("/admin/x/", h())
                    .route("/_engine/health", h())
                    .route("no-slash", h())
                    .route("/ok/", h())
                    .route("/ok/", h())
                    .query("Bad-Name", "SELECT 1", &[])
                    .query("fine", "SELECT 1", &["nonsense"])
                    .migration("1_x", "SELECT 1")
                    .migration("0001_a", "SELECT 1")
                    .migration("0001_b", "SELECT 1"),
            );
            assert_eq!(e.len(), 8, "{e:#?}");
            assert!(e[0].contains("belong to the engine"));
            assert!(e[3].contains("registered twice"));
            assert!(e[7].contains("number 0001"));
            let ok = errors(
                App::new()
                    .route("/administration-notes/", h())
                    .route("/notes/{id}/", h())
                    .query("recent", "SELECT 1;", &["c:signups", "i:note:3"])
                    .migration("0001_a", "SELECT 1")
                    .migration("0002_b", "SELECT 1"),
            );
            assert!(ok.is_empty(), "{ok:#?}");
        }

        #[cfg(feature = "jobs")]
        #[test]
        fn engine_job_kinds_are_reserved() {
            let e = errors(
                App::new()
                    .job("mail.send", |_| async { Ok(()) })
                    .job("Bad", |_| async { Ok(()) })
                    .job("signup.welcome", |_| async { Ok(()) }),
            );
            assert_eq!(e.len(), 2, "{e:#?}");
        }

        #[test]
        fn route_methods_are_read_from_the_router() {
            use axum::routing::{any, delete, get, post, put};
            let f = || async { "x" };
            let app = App::new()
                .route("/a/", get(f))
                .route("/b/", post(f).delete(f))
                .route("/c/", put(f).get(f))
                .route("/d/", any(f))
                .route("/e/", delete(f));
            let m: Vec<_> = app
                .reg
                .server
                .routes
                .iter()
                .map(|r| r.methods.clone())
                .collect();
            assert_eq!(
                m,
                [
                    vec!["GET"],
                    vec!["POST", "DELETE"],
                    vec!["GET", "PUT"],
                    vec!["*"],
                    vec!["DELETE"]
                ]
            );
        }

        #[test]
        fn template_values_bind_with_their_types() {
            assert_eq!(arg(&Value::from(5)), Arg::I64(Some(5)));
            assert_eq!(arg(&Value::from(1.5)), Arg::F64(Some(1.5)));
            assert_eq!(arg(&Value::from("a")), Arg::Text(Some("a".into())));
            assert_eq!(arg(&Value::from(true)), Arg::Bool(Some(true)));
            assert_eq!(arg(&Value::from(())), Arg::Text(None));
            assert_eq!(
                arg(&Value::from(vec![1, 2])),
                Arg::Json(Some(serde_json::json!([1, 2])))
            );
        }

        #[test]
        fn queries_are_wrapped_to_rows_of_json() {
            let app = App::new().query("recent", " SELECT a FROM t ORDER BY a ; ", &[]);
            let q = &app.reg.server.queries["recent"];
            assert_eq!(
                q.sql,
                "SELECT to_jsonb(q) FROM (SELECT a FROM t ORDER BY a) AS q"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_commands_may_not_shadow_the_engine() {
        let app = App::new()
            .command(clap::Command::new("serve"), |_| Ok(()))
            .command(clap::Command::new("stats"), |_| Ok(()))
            .command(clap::Command::new("stats"), |_| Ok(()));
        assert_eq!(app.errors.len(), 2, "{:#?}", app.errors);
        // `--site` is added.
        let t = &app.tasks[1];
        let m = t
            .command()
            .try_get_matches_from(["stats", "--site", "x"])
            .unwrap();
        assert_eq!(m.get_one::<PathBuf>("site").unwrap(), &PathBuf::from("x"));
    }
}
