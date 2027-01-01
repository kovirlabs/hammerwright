//! The test client and factories (feature `testing`, for a site crate's
//! `[dev-dependencies]`; production binaries never carry it).
//!
//! A [`TestApp`] is the site's whole server, in the test's process: the
//! router `engine serve` answers with (the engine's routes, the site
//! crate's handlers, request pages, forms, accounts, the admin, published
//! files) on a fresh PostgreSQL database with every migration applied and,
//! optionally, a fixture loaded. Requests go straight into the router (no
//! socket, no second process); each [`Client`] is a browser: a cookie jar,
//! redirects followed, `Origin` sent on unsafe requests, forms submitted
//! with their hidden fields (CSRF tokens included), and sign-in through
//! the real account pages.
//!
//! ```no_run
//! # async fn t() {
//! use engine_cli::testing::TestApp;
//!
//! let site = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
//! // An app crate passes its registrations: `.app(my_site::app())`.
//! let Some(app) = TestApp::new(site).start().await else {
//!     return; // no ENGINE_TEST_DATABASE_URL: skipped
//! };
//! let note = app.factory("note").set("title", "Hello").create().await;
//! app.publish().await;
//! let browser = app.client();
//! let page = browser.get(&format!("/notes/{}/", note["slug"].as_str().unwrap())).await;
//! page.assert_status(200).assert_text("h1", "Hello");
//! page.assert_queries_at_most(10);
//! # }
//! ```
//!
//! What a test can drive besides requests: [`TestApp::run_jobs`] runs the
//! queued jobs to completion on the test's task (`jobs`), [`TestApp::mail`]
//! is the mail they delivered (captured, never sent: `mail`),
//! [`TestApp::publish`] publishes pending changes now (`publish`; `serve`
//! does it within ~50 ms of a change), [`Client::live`] follows
//! `/_engine/live` and awaits events (`realtime`), and every response
//! carries the queries its request ran ([`TestResponse::queries`], the
//! query log of `engine dev`) for "no N+1" assertions.
//!
//! Factories ([`TestApp::factory`]) make valid rows: every content type
//! has one built from its type file (required fields get a value, unique
//! ones a sequence number), and an app crate registers its own tables'
//! with [`crate::App::factory`].
//!
//! Without `ENGINE_TEST_DATABASE_URL` [`Builder::start`] returns `None`
//! (the test is skipped, as for [`crate::fixtures::FixtureDb`]). The test
//! database is dropped when the [`TestApp`] is.

pub mod html;

use std::collections::HashMap;
use std::future::{Future, IntoFuture};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result};
use axum::body::{Body, Bytes, HttpBody as _};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use engine_core::builder::{self, BuildOptions};
use engine_core::dev::QueryRecord;
use engine_core::serve::ServeConfig;
use engine_db::Db;
use serde_json::{Map, Value as Json};
use tower::ServiceExt as _;

use crate::App;
use crate::app::{Context, FactoryContext};
pub use html::{Document, Element};

/// The request path's own pieces, for `tests/layers.rs`, which times each
/// layer by itself (DECISIONS.md, "Per-layer speed budget"). Not an API.
#[doc(hidden)]
#[cfg(any(feature = "auth", feature = "forms"))]
pub mod internals {
    pub use crate::i18n::layer as language_layer;
    pub use crate::request::{Rendered, RequestMode, page_response};
}

/// The address requests appear to come from (login rate limits, the health
/// endpoint's detail).
const PEER: ([u8; 4], u16) = ([127, 0, 0, 1], 49152);

/// The password [`Client::login_as`] gives its accounts.
pub const PASSWORD: &str = "test client password 0123";

/// What a [`TestApp`] starts from (see [`TestApp::new`]).
pub struct Builder {
    site: PathBuf,
    app: Option<App>,
    fixture: Option<String>,
}

impl Builder {
    /// The site crate's registrations (handlers, queries, jobs, hooks,
    /// migrations, factories): `.app(my_site::app())`. The first app of a
    /// test process is the one used (they are process-wide, like
    /// `App::run`'s).
    pub fn app(mut self, app: App) -> Self {
        self.app = Some(app);
        self
    }

    /// Load `fixtures/<name>/` into the fresh database.
    pub fn fixture(mut self, name: &str) -> Self {
        self.fixture = Some(name.to_string());
        self
    }

    /// Create the database, build the site into a copy of its folder and
    /// wire the server. `None` without `ENGINE_TEST_DATABASE_URL`. Panics
    /// when the site does not start (it is for tests).
    pub async fn start(self) -> Option<TestApp> {
        TestApp::start_from(self).await
    }
}

/// The site's server in the test's process, on its own fresh database
/// (see the module documentation). Dropping it drops the database.
pub struct TestApp {
    s: Arc<Shared>,
    tasks: Vec<tokio::task::AbortHandle>,
    test_db: Option<engine_db::testing::TestDb>,
    dir: PathBuf,
}

struct Shared {
    router: axum::Router,
    current: crate::server::CurrentRenderer,
    compartments: Arc<engine_core::compartments::Registry>,
    #[cfg(feature = "admin")]
    control: Option<Arc<crate::control::ControlRoom>>,
    /// `http://localhost` or the site's `base_url`.
    origin: String,
    host: String,
    db: Db,
    site: PathBuf,
    cx: Context,
    #[cfg(feature = "jobs")]
    jobs: Option<(engine_jobs::Handlers, engine_jobs::WorkerOptions)>,
    #[cfg(feature = "mail")]
    mail: engine_mail::Capture,
    #[cfg(feature = "publish")]
    publisher: Option<Arc<engine_publish::Publisher>>,
    #[cfg(feature = "content")]
    store: Option<engine_content::store::Store>,
    seqs: Mutex<HashMap<String, u64>>,
    #[cfg(feature = "auth")]
    users: AtomicU64,
    /// The software passkeys of accounts [`TestApp::create_user`] made.
    #[cfg(feature = "auth")]
    keys: Mutex<HashMap<String, engine_auth::webauthn::softkey::SoftKey>>,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        if let Some(db) = self.test_db.take() {
            db.cleanup_blocking();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Folders of a site that are not the site: build output, Cargo's, VCS.
fn skipped(name: &str, output: &str) -> bool {
    matches!(name, "target" | ".git" | ".engine" | "node_modules") || name == output
}

fn copy_tree(from: &Path, to: &Path, output: &str) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let e = e?;
        let name = e.file_name();
        if skipped(&name.to_string_lossy(), output) {
            continue;
        }
        let path = e.path();
        if path.is_dir() {
            copy_tree(&path, &to.join(&name), "")?;
        } else {
            std::fs::copy(&path, to.join(&name))
                .with_context(|| format!("copying {}", path.display()))?;
        }
    }
    Ok(())
}

/// A folder of its own under the system's temporary folder.
fn temp_folder() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "hammerwright-test-{}-{}-{nanos}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ))
}

impl TestApp {
    /// A test app for the site folder `site` (an app crate's is
    /// `env!("CARGO_MANIFEST_DIR")`); see [`Builder`].
    #[allow(clippy::new_ret_no_self)]
    pub fn new(site: impl AsRef<Path>) -> Builder {
        Builder {
            site: site.as_ref().to_path_buf(),
            app: None,
            fixture: None,
        }
    }

    async fn start_from(b: Builder) -> Option<TestApp> {
        if let Some(app) = b.app {
            app.install()
                .unwrap_or_else(|e| panic!("the app's registrations: {e:#}"));
        }
        engine_core::dev::enable_for_tests();
        let site = b
            .site
            .canonicalize()
            .unwrap_or_else(|e| panic!("site folder {}: {e}", b.site.display()));
        let f = match &b.fixture {
            Some(name) => crate::fixtures::FixtureDb::create(&site, name).await?,
            None => crate::fixtures::FixtureDb::fresh(&site).await?,
        };
        let test_db = f.into_test();
        let pools = test_db.pools();
        let urls = test_db
            .users
            .as_ref()
            .map(|(users, _)| (test_db.url.clone(), users.clone()));
        let dir = temp_folder();
        let started = tokio::task::spawn_blocking({
            let dir = dir.clone();
            move || wire(&site, &dir, pools, urls)
        })
        .await
        .expect("the test app's start panicked");
        let (s, background) = match started {
            Ok(x) => x,
            Err(e) => {
                test_db.cleanup_blocking();
                let _ = std::fs::remove_dir_all(&dir);
                panic!("the test app did not start: {e:#}");
            }
        };
        #[allow(unused_mut)]
        let mut tasks: Vec<tokio::task::AbortHandle> =
            background.iter().map(|t| t.abort_handle()).collect();
        // Compartments that could not start are tried again, as by
        // `serve` (the shedding monitor is left out: a test machine's load
        // is not the app's).
        tasks.push(s.compartments.spawn_supervisor().abort_handle());
        // What `serve` runs beside the publish path: the batch reports'
        // evictions and live events, and the site's publish hooks.
        #[cfg(feature = "publish")]
        if let Some(p) = &s.publisher {
            let w = &s.cx;
            if let Some(h) = crate::app::spawn_publish_hooks(p, w) {
                tasks.push(h.abort_handle());
            }
            let current: crate::server::CurrentRenderer = {
                let p = p.clone();
                Arc::new(move || p.renderer())
            };
            let h = crate::server::spawn_reports(
                p,
                s.compartments.clone(),
                current,
                #[cfg(feature = "search")]
                None,
                #[cfg(feature = "realtime")]
                s.cx.live_hub().clone(),
                s.db.clone(),
            );
            tasks.push(h.abort_handle());
        }
        Some(TestApp {
            s,
            tasks,
            test_db: Some(test_db),
            dir,
        })
    }

    /// A browser: its own cookie jar (sign in on one client, stay signed
    /// out on another).
    pub fn client(&self) -> Client {
        Client {
            s: self.s.clone(),
            jar: Arc::default(),
        }
    }

    /// The router itself, as `engine serve` mounts it, for a test that
    /// times requests: no cookie jar, no query log.
    pub fn router(&self) -> axum::Router {
        self.s.router.clone()
    }

    /// The renderer that answers pages now.
    pub fn renderer(&self) -> Arc<engine_core::builder::Renderer> {
        (self.s.current)()
    }

    /// The control room (with the admin): its levers, readings and
    /// sessions (DECISIONS.md, "The control room").
    #[cfg(feature = "admin")]
    pub fn control(&self) -> Option<&Arc<crate::control::ControlRoom>> {
        self.s.control.as_ref()
    }

    /// The server's compartments (DECISIONS.md, "Compartments: the
    /// core"): their states, and with the `fault-injection` feature the
    /// faults to put into them.
    pub fn compartments(&self) -> &Arc<engine_core::compartments::Registry> {
        &self.s.compartments
    }

    /// The site's content store (`content` feature): for tests that save
    /// as the admin does (translations, revisions).
    #[cfg(feature = "content")]
    pub fn store(&self) -> Option<&engine_content::store::Store> {
        self.s.store.as_ref()
    }

    /// The test database (migrations applied, fixture loaded).
    pub fn db(&self) -> &Db {
        &self.s.db
    }

    /// The database accounts are in: [`TestApp::db`], unless the test has a
    /// users database (`ENGINE_TEST_USERS_DATABASE`).
    #[cfg(feature = "auth")]
    pub fn users_db(&self) -> &Db {
        self.s.cx.auth().db()
    }

    /// What the site's handlers get (`render`, `enqueue`, `notify`...).
    pub fn context(&self) -> &Context {
        &self.s.cx
    }

    /// The copy of the site folder the server runs on (its build output
    /// is there).
    pub fn site(&self) -> &Path {
        &self.s.site
    }

    /// The address the client's requests are made to (`[site] base_url`,
    /// else `http://localhost`).
    pub fn origin(&self) -> &str {
        &self.s.origin
    }

    /// Publish what changed since the last publish now (render the pages
    /// that depend on it, drop cached fragments, tell live regions):
    /// `serve`'s publish listener does this within ~50 ms of a change; a
    /// test says when. `None` when the site publishes nothing.
    #[cfg(feature = "publish")]
    pub async fn publish(&self) -> Option<engine_publish::PublishReport> {
        let p = self.s.publisher.clone()?;
        let r = tokio::task::spawn_blocking(move || p.process_pending())
            .await
            .expect("publishing panicked")
            .unwrap_or_else(|e| panic!("publishing failed: {e:#}"));
        Some(r)
    }

    /// Queue a job (as a handler does with `cx.enqueue`).
    #[cfg(feature = "jobs")]
    pub async fn enqueue(&self, kind: &str, payload: Json) -> i64 {
        self.s
            .cx
            .enqueue(kind, payload)
            .await
            .unwrap_or_else(|e| panic!("queueing {kind}: {e:#}"))
    }

    /// Run every job that is due, on this task, until none is left (jobs
    /// they queue run too; `mail.send` delivers into [`TestApp::mail`]). A
    /// failed attempt is retried later, as by `serve`'s workers, so it is
    /// not run again here: see [`engine_jobs::Ran::failed`].
    #[cfg(feature = "jobs")]
    pub async fn run_jobs(&self) -> engine_jobs::Ran {
        // Account mail is queued after the answer.
        #[cfg(feature = "auth")]
        self.s.cx.auth().settle().await;
        let Some((handlers, opts)) = &self.s.jobs else {
            return engine_jobs::Ran::default();
        };
        engine_jobs::run_pending(&self.s.db, handlers, opts)
            .await
            .unwrap_or_else(|e| panic!("running jobs: {e:#}"))
    }

    /// The mail delivered so far (by [`TestApp::run_jobs`]: messages are
    /// queued and delivered by the `mail.send` job), oldest first. Nothing
    /// is ever sent.
    #[cfg(feature = "mail")]
    pub fn mail(&self) -> Vec<engine_mail::Captured> {
        let mut m = self.s.mail.list();
        m.reverse();
        m
    }

    /// Forget the mail delivered so far.
    #[cfg(feature = "mail")]
    pub fn clear_mail(&self) {
        self.s.mail.clear();
    }

    /// Turn password sign-in on (off by default; never for
    /// administrators), as `engine user passwords on --accept-risk` does.
    #[cfg(feature = "auth")]
    pub async fn passwords_on(&self) {
        self.s
            .cx
            .auth()
            .set_passwords(true, true, &tester())
            .await
            .expect("turning passwords on");
    }

    /// An account with `roles` (`roles` feature; none without it) and
    /// [`PASSWORD`], made through the same code as `engine user create`.
    #[cfg(feature = "auth")]
    pub async fn create_user(&self, email: &str, roles: &[&str]) -> engine_auth::User {
        let roles: Vec<String> = roles.iter().map(|r| r.to_string()).collect();
        let user = self
            .s
            .cx
            .auth()
            .create_user(email, "Test User", Some(PASSWORD), &roles, &tester())
            .await
            .unwrap_or_else(|e| panic!("creating {email}: {e}"));
        let (user, mut keys) = enrol_passkeys(self.s.cx.auth(), user, 1).await;
        self.s
            .keys
            .lock()
            .unwrap()
            .insert(user.email.clone(), keys.remove(0));
        user
    }

    /// A factory for `name`: the site's own (`App::factory`), else a
    /// content type's built-in one.
    pub fn factory(&self, name: &str) -> Factory {
        Factory {
            s: self.s.clone(),
            name: name.to_string(),
            values: Map::new(),
            #[cfg(feature = "content")]
            status: Some(engine_content::store::Status::Published),
            #[cfg(feature = "content")]
            slug: None,
        }
    }
}

/// Wire the server for a copy of `site` in `dir` on `pools` (blocking: off the
/// runtime's threads).
#[allow(clippy::type_complexity)]
fn wire(
    site: &Path,
    dir: &Path,
    pools: engine_db::Pools,
    urls: Option<(String, String)>,
) -> Result<(Arc<Shared>, Vec<tokio::task::JoinHandle<()>>)> {
    let rt = tokio::runtime::Handle::current();
    let db = pools.site.clone();
    let (cfg, _) = builder::load_config(site)?;
    let copy = dir.join("site");
    // The output folder, when it is a folder of the site's (not copied).
    let output_name = cfg.site.output.to_string_lossy().into_owned();
    copy_tree(site, &copy, &output_name)?;
    // With a users database, the copy says so, as such a site's file does.
    if let Some((url, users)) = urls {
        let file = copy.join("site.toml");
        let mut t: toml::Table = std::fs::read_to_string(&file)?.parse()?;
        let db = t
            .entry("database")
            .or_insert_with(|| toml::Table::new().into())
            .as_table_mut()
            .context("[database] is not a table")?;
        db.insert("url".into(), url.into());
        db.insert("users_url".into(), users.into());
        std::fs::write(&file, toml::to_string(&t)?)?;
    }
    let (cfg, _) = builder::load_config(&copy)?;
    let opts = BuildOptions::default();
    crate::build_any_on(&copy, &opts, &db, &rt).context("building the site")?;
    let output = builder::output_dir(&copy, &cfg, &opts);
    std::fs::create_dir_all(&output)?;
    let origin = if cfg.site.base_url.is_empty() {
        "http://localhost".to_string()
    } else {
        cfg.site.base_url.trim_end_matches('/').to_string()
    };
    let host = origin
        .split_once("://")
        .map_or(origin.as_str(), |(_, h)| h)
        .split('/')
        .next()
        .unwrap_or("localhost")
        .to_string();
    #[cfg(feature = "auth")]
    let auth_cfg = engine_auth::AuthConfig::from_site(cfg.auth.as_ref())?;
    #[cfg(feature = "auth")]
    let (secure, behind_proxy) = (auth_cfg.cookie_secure, auth_cfg.behind_proxy);
    #[cfg(all(feature = "forms", not(feature = "auth")))]
    let (secure, behind_proxy) = (true, false);
    #[cfg(feature = "forms")]
    let spool = Arc::new(engine_forms::spool::Spool::open(
        &copy.join(".engine/spool/forms"),
        engine_core::limits::current().form_spool_bytes,
    )?);
    #[cfg(feature = "mail")]
    let capture = engine_mail::Capture::new();
    let w = crate::server::wire(crate::server::Wire {
        site: &copy,
        cfg: &cfg,
        pools,
        rt: &rt,
        output: output.clone(),
        public_url: origin.clone(),
        addr: "the test client".into(),
        quiet: true,
        drafts: false,
        workers: false,
        dev: None,
        config: ServeConfig {
            root: output,
            ..Default::default()
        },
        #[cfg(feature = "mail")]
        capture: Some(capture.clone()),
        #[cfg(any(feature = "auth", feature = "forms"))]
        anon: engine_core::web::AnonCsrf { secure },
        #[cfg(any(feature = "auth", feature = "forms"))]
        behind_proxy,
        #[cfg(feature = "auth")]
        auth_cfg,
        #[cfg(feature = "forms")]
        spool,
        #[cfg(feature = "forms")]
        offline_forms: None,
    })?;
    let compartments = w.compartments.clone();
    #[cfg(feature = "admin")]
    let control = w.control.clone();
    let router = engine_core::serve::router(w.config)?;
    #[cfg(feature = "jobs")]
    let jobs = match w.jobs_parts {
        Some(p) => {
            let mut opts = engine_jobs::WorkerOptions::from_config(&p.config)?;
            opts.compartments = Some(w.compartments.clone());
            Some((p.handlers, opts))
        }
        None => None,
    };
    #[cfg(feature = "content")]
    let store = if engine_content::site::uses_content(&copy, &cfg) {
        let reg = engine_content::Registry::load(&copy)?;
        Some(engine_content::store::Store::new(db.clone(), Arc::new(reg)))
    } else {
        None
    };
    let s = Shared {
        router,
        current: w.current,
        compartments,
        #[cfg(feature = "admin")]
        control,
        origin,
        host,
        db,
        site: copy,
        cx: w.app_cx,
        #[cfg(feature = "jobs")]
        jobs,
        #[cfg(feature = "mail")]
        mail: capture,
        #[cfg(feature = "publish")]
        publisher: w.publisher,
        #[cfg(feature = "content")]
        store,
        seqs: Mutex::default(),
        #[cfg(feature = "auth")]
        users: AtomicU64::new(0),
        #[cfg(feature = "auth")]
        keys: Mutex::default(),
    };
    Ok((Arc::new(s), w.background))
}

// ----- the client ----------------------------------------------------------------

/// A browser on the test app (see [`TestApp::client`]). Cheap to clone;
/// clones share the cookie jar.
#[derive(Clone)]
pub struct Client {
    s: Arc<Shared>,
    jar: Arc<Mutex<Jar>>,
}

/// Cookies by name (the site is one origin; paths are honoured).
#[derive(Default, Debug)]
struct Jar(Vec<Cookie>);

#[derive(Debug, Clone)]
struct Cookie {
    name: String,
    value: String,
    path: String,
}

impl Jar {
    fn header(&self, path: &str) -> Option<String> {
        let v: Vec<String> = self
            .0
            .iter()
            .filter(|c| path.starts_with(&c.path))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        (!v.is_empty()).then(|| v.join("; "))
    }

    fn store(&mut self, headers: &HeaderMap) {
        for v in headers.get_all(header::SET_COOKIE) {
            let Ok(v) = v.to_str() else { continue };
            let mut parts = v.split(';');
            let Some((name, value)) = parts.next().and_then(|p| p.trim().split_once('=')) else {
                continue;
            };
            let mut path = "/".to_string();
            let mut gone = value.is_empty();
            for a in parts {
                let (k, val) = a.trim().split_once('=').unwrap_or((a.trim(), ""));
                match k.to_ascii_lowercase().as_str() {
                    "path" => path = val.to_string(),
                    "max-age" => gone |= val.trim().parse::<i64>().is_ok_and(|n| n <= 0),
                    "expires" => gone |= val.contains("1970"),
                    _ => {}
                }
            }
            self.0.retain(|c| !(c.name == name && c.path == path));
            if !gone {
                self.0.push(Cookie {
                    name: name.to_string(),
                    value: value.to_string(),
                    path,
                });
            }
        }
    }
}

impl Client {
    /// `GET path` (await it, or set headers first).
    pub fn get(&self, path: &str) -> Request {
        self.request(Method::GET, path)
    }

    /// `POST path`; give it a body with [`Request::form`] or
    /// [`Request::json`].
    pub fn post(&self, path: &str) -> Request {
        self.request(Method::POST, path)
    }

    pub fn put(&self, path: &str) -> Request {
        self.request(Method::PUT, path)
    }

    pub fn patch(&self, path: &str) -> Request {
        self.request(Method::PATCH, path)
    }

    pub fn delete(&self, path: &str) -> Request {
        self.request(Method::DELETE, path)
    }

    /// A request with any method. `path` is a path with an optional query
    /// (`/notes/?page=2`), or an address on the site's origin.
    pub fn request(&self, method: Method, path: &str) -> Request {
        Request {
            client: self.clone(),
            method,
            path: self.local(path).unwrap_or_else(|| path.to_string()),
            headers: HeaderMap::new(),
            body: Bytes::new(),
            follow: true,
        }
    }

    /// The value of cookie `name`, if the jar has it.
    pub fn cookie(&self, name: &str) -> Option<String> {
        self.jar
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .0
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.value.clone())
    }

    /// `to` as a path on this site, if it is one.
    fn local(&self, to: &str) -> Option<String> {
        if to.starts_with('/') {
            return Some(to.to_string());
        }
        to.strip_prefix(&self.s.origin)
            .map(|p| if p.is_empty() { "/".into() } else { p.into() })
            .filter(|p: &String| p.starts_with('/'))
    }

    /// Sign in through the account pages (`/account/login/`, its form with
    /// the CSRF token, the session cookie into this client's jar). Panics
    /// when the site refuses (wrong password, two-factor sign-in on). The
    /// page the sign-in sent the browser to (for an account without admin
    /// rights the admin answers `403`; sign-in is done either way).
    #[cfg(feature = "auth")]
    pub async fn login(&self, email: &str, password: &str) -> TestResponse {
        let page = self.get("/account/login/").await;
        page.assert_status(200);
        let r = page
            .form_with("password")
            .set("email", email)
            .set("password", password)
            .request()
            .no_redirects()
            .await;
        let to = r.header("location").and_then(|l| self.local(l));
        let signed_in = r.status() == StatusCode::SEE_OTHER
            && r.headers().contains_key(header::SET_COOKIE)
            && to
                .as_deref()
                .is_some_and(|t| !t.starts_with("/account/totp/"));
        assert!(
            signed_in,
            "signing in as {email} failed: {} at {}\n{}",
            r.status(),
            r.url,
            excerpt(&r.text)
        );
        self.get(&to.unwrap_or_else(|| "/".into())).await
    }

    /// A new account with `roles` (`[]` for a member, `["admin"]`...),
    /// signed in on this client: `user<n>@example.org`.
    #[cfg(feature = "auth")]
    pub async fn login_as(&self, roles: &[&str]) -> engine_auth::User {
        let n = self.s.users.fetch_add(1, Ordering::Relaxed) + 1;
        let email = format!("user{n}@example.org");
        let roles_v: Vec<String> = roles.iter().map(|r| r.to_string()).collect();
        let user = self
            .s
            .cx
            .auth()
            .create_user(
                &email,
                &format!("User {n}"),
                Some(PASSWORD),
                &roles_v,
                &tester(),
            )
            .await
            .unwrap_or_else(|e| panic!("creating {email}: {e}"));
        // Passwords are off by default (and never for administrators):
        // sign in with a software passkey, as a phone would.
        let (user, mut keys) = enrol_passkeys(self.s.cx.auth(), user, 1).await;
        self.passkey_login("/account/login/", &email, &mut keys[0])
            .await;
        user
    }

    /// Sign in as an account [`TestApp::create_user`] made, with its
    /// software passkey (passwords are off by default).
    #[cfg(feature = "auth")]
    pub async fn sign_in(&self, email: &str) -> TestResponse {
        self.sign_in_at("/account/login/", email).await
    }

    /// [`Client::sign_in`] from the login page at `login_path`, such as a
    /// sign-in link carrying `?next=`: its hidden fields are kept, so the
    /// response is the page the link returns to.
    #[cfg(feature = "auth")]
    pub async fn sign_in_at(&self, login_path: &str, email: &str) -> TestResponse {
        let mut key = self
            .s
            .keys
            .lock()
            .unwrap()
            .remove(email)
            .unwrap_or_else(|| panic!("{email} was not made by create_user"));
        let r = self.passkey_login(login_path, email, &mut key).await;
        self.s.keys.lock().unwrap().insert(email.to_string(), key);
        r
    }

    /// The software passkey of `email` (an account [`TestApp::create_user`]
    /// made) answering `options` (the JSON a passkey options endpoint
    /// sent, such as the control room's door or its lever re-check).
    #[cfg(feature = "auth")]
    pub fn passkey_answer(&self, email: &str, options: &Json) -> String {
        let origin = self.passkey_origin();
        let mut keys = self.s.keys.lock().unwrap();
        let key = keys
            .get_mut(email)
            .unwrap_or_else(|| panic!("{email} was not made by create_user"));
        key.get(options, &origin)
    }

    /// The answer of a passkey no account has registered.
    #[cfg(feature = "auth")]
    pub fn stranger_passkey_answer(&self, options: &Json) -> String {
        engine_auth::webauthn::softkey::SoftKey::new().get(options, &self.passkey_origin())
    }

    #[cfg(feature = "auth")]
    fn passkey_origin(&self) -> String {
        self.s
            .cx
            .auth()
            .relying_party()
            .expect("relying party")
            .origin
    }

    /// Sign in with `key` through the passkey form of the login page at
    /// `login_path` (its
    /// options request, the signed answer, the session cookie into this
    /// client's jar). Panics when the site refuses.
    #[cfg(feature = "auth")]
    async fn passkey_login(
        &self,
        login_path: &str,
        email: &str,
        key: &mut engine_auth::webauthn::softkey::SoftKey,
    ) -> TestResponse {
        let page = self.get(login_path).await;
        page.assert_status(200);
        let form = page.form_with("credential");
        let csrf = form.get("_csrf").unwrap_or_default().to_string();
        let opts: Json = self
            .post("/account/passkey/options/")
            .form(&[("_csrf", &csrf), ("purpose", "login")])
            .send()
            .await
            .json();
        let origin = self
            .s
            .cx
            .auth()
            .relying_party()
            .expect("relying party")
            .origin;
        let answer = key.get(&opts, &origin);
        let r = form
            .set("credential", &answer)
            .request()
            .no_redirects()
            .await;
        let to = r.header("location").and_then(|l| self.local(l));
        assert!(
            r.status() == StatusCode::SEE_OTHER && r.headers().contains_key(header::SET_COOKIE),
            "signing in as {email} with a passkey failed: {} at {}\n{}",
            r.status(),
            r.url,
            excerpt(&r.text)
        );
        self.get(&to.unwrap_or_else(|| "/".into())).await
    }

    /// Follow `tags` at the engine's live endpoint (`/_engine/live`), as a
    /// live region does. Panics unless the stream opened (`403` for a tag
    /// that is not public).
    #[cfg(feature = "realtime")]
    pub async fn live(&self, tags: &[&str]) -> LiveStream {
        self.stream(&format!("/_engine/live?tags={}", tags.join(",")))
            .await
    }

    /// An event stream from any path (a handler using `Context::live`).
    /// Panics unless it answered `200` with `text/event-stream`.
    pub async fn stream(&self, path: &str) -> LiveStream {
        let req = self.get(path);
        let (status, headers, body, _) = self
            .call(&req.method, &req.path, &req.headers, Bytes::new(), false)
            .await;
        let is_stream = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        if status != StatusCode::OK || !is_stream {
            let text = axum::body::to_bytes(body, 1 << 20)
                .await
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            panic!("{path}: expected an event stream, got {status}\n{text}");
        }
        LiveStream {
            body,
            buf: String::new(),
        }
    }

    /// One request into the router: `(status, headers, body, queries)`.
    async fn call(
        &self,
        method: &Method,
        path: &str,
        extra: &HeaderMap,
        body: Bytes,
        collect: bool,
    ) -> (StatusCode, HeaderMap, Body, Vec<QueryRecord>) {
        let mut b = axum::http::Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, &self.s.host)
            .header(header::USER_AGENT, "hammerwright-test-client")
            .header(header::ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8");
        let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        if !safe {
            // A browser's same-origin request.
            b = b
                .header(header::ORIGIN, &self.s.origin)
                .header("sec-fetch-site", "same-origin");
        }
        let jar = self
            .jar
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .header(path.split('?').next().unwrap_or(path));
        if let Some(c) = jar {
            b = b.header(header::COOKIE, c);
        }
        let mut req = b.body(Body::from(body)).expect("a valid request");
        for (k, v) in extra {
            req.headers_mut().insert(k.clone(), v.clone());
        }
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from(PEER)));
        let log = engine_core::dev::RequestLog::new();
        let router = self.s.router.clone();
        let (status, headers, body) = engine_core::dev::scope(log.clone(), async move {
            let resp = router.oneshot(req).await.expect("the router is infallible");
            let (parts, body) = resp.into_parts();
            let body = if collect {
                let bytes = axum::body::to_bytes(body, usize::MAX)
                    .await
                    .expect("reading the response body");
                Body::from(bytes)
            } else {
                body
            };
            (parts.status, parts.headers, body)
        })
        .await;
        self.jar
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .store(&headers);
        (status, headers, body, log.queries())
    }
}

/// A request being made (see [`Client::get`]): set headers and a body,
/// then `.await` it (or [`Request::send`]).
#[must_use = "a request does nothing until it is awaited"]
pub struct Request {
    client: Client,
    method: Method,
    path: String,
    headers: HeaderMap,
    body: Bytes,
    follow: bool,
}

impl Request {
    /// Add a header (replacing one of the same name).
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(
            HeaderName::try_from(name).expect("a header name"),
            HeaderValue::try_from(value).expect("a header value"),
        );
        self
    }

    /// A form body (`application/x-www-form-urlencoded`). Engine forms need
    /// their CSRF token: submit them from their page with
    /// [`TestResponse::form`] instead.
    pub fn form(self, fields: &[(&str, &str)]) -> Self {
        let pairs: Vec<(String, String)> = fields
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        self.body(
            urlencode(&pairs).into_bytes(),
            "application/x-www-form-urlencoded",
        )
    }

    /// A JSON body.
    pub fn json(self, value: &Json) -> Self {
        self.body(value.to_string().into_bytes(), "application/json")
            .header("accept", "application/json")
    }

    /// A body of any type.
    pub fn body(mut self, body: impl Into<Bytes>, content_type: &str) -> Self {
        self.body = body.into();
        self.header("content-type", content_type)
    }

    /// Do not follow redirects (the `3xx` is the response).
    pub fn no_redirects(mut self) -> Self {
        self.follow = false;
        self
    }

    /// Make the request (following same-site redirects, at most 10).
    pub async fn send(self) -> TestResponse {
        let Request {
            client,
            mut method,
            mut path,
            mut headers,
            mut body,
            follow,
        } = self;
        let mut redirects = Vec::new();
        loop {
            let (status, h, b, queries) = client
                .call(&method, &path, &headers, body.clone(), true)
                .await;
            let bytes = axum::body::to_bytes(b, usize::MAX)
                .await
                .expect("reading the response body");
            let location = h
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|l| client.local(l));
            if follow
                && status.is_redirection()
                && redirects.len() < 10
                && let Some(to) = location
            {
                redirects.push(path.clone());
                // 307/308 repeat the request; the others become a GET.
                if !matches!(status.as_u16(), 307 | 308) {
                    method = Method::GET;
                    body = Bytes::new();
                    headers.remove(header::CONTENT_TYPE);
                }
                path = to;
                continue;
            }
            return TestResponse {
                client,
                status,
                headers: h,
                text: String::from_utf8_lossy(&bytes).into_owned(),
                body: bytes,
                url: path,
                redirects,
                queries,
            };
        }
    }
}

impl IntoFuture for Request {
    type Output = TestResponse;
    type IntoFuture = Pin<Box<dyn Future<Output = TestResponse> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

fn urlencode(pairs: &[(String, String)]) -> String {
    fn enc(s: &str, out: &mut String) {
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                    out.push(b as char)
                }
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
    }
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        enc(k, &mut out);
        out.push('=');
        enc(v, &mut out);
    }
    out
}

fn excerpt(s: &str) -> String {
    const MAX: usize = 2000;
    if s.len() <= MAX {
        return s.to_string();
    }
    let mut end = MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}... ({} bytes)", &s[..end], s.len())
}

/// A response, with what its request did. The `assert_*` methods panic
/// with the status and the body, and return the response for chaining.
pub struct TestResponse {
    client: Client,
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
    text: String,
    url: String,
    redirects: Vec<String>,
    queries: Vec<QueryRecord>,
}

impl std::fmt::Debug for TestResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}\n{}", self.status, self.url, excerpt(&self.text))
    }
}

impl TestResponse {
    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// A header's value, if it has one that is text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The body as text (lossy UTF-8).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The body as JSON (panics if it is not).
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "{} {}: not the JSON expected ({e}):\n{}",
                self.status,
                self.url,
                excerpt(&self.text)
            )
        })
    }

    /// The path the response came from (after redirects).
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The paths redirected from, in order.
    pub fn redirects(&self) -> &[String] {
        &self.redirects
    }

    /// The body parsed as HTML.
    pub fn html(&self) -> Document {
        Document::parse(&self.text)
    }

    /// The text of every element matching `selector`.
    pub fn select_text(&self, selector: &str) -> Vec<String> {
        self.html()
            .select(selector)
            .iter()
            .map(|e| e.text())
            .collect()
    }

    pub fn assert_status(&self, want: u16) -> &Self {
        assert_eq!(
            self.status.as_u16(),
            want,
            "{} {}: expected status {want}\n{}",
            self.status,
            self.url,
            excerpt(&self.text)
        );
        self
    }

    pub fn assert_header(&self, name: &str, want: &str) -> &Self {
        assert_eq!(
            self.header(name),
            Some(want),
            "{} {}: header {name}\nall headers: {:?}",
            self.status,
            self.url,
            self.headers
        );
        self
    }

    /// The body contains `text` (as it is sent: HTML escapes included).
    pub fn assert_contains(&self, text: &str) -> &Self {
        assert!(
            self.text.contains(text),
            "{} {}: no `{text}` in\n{}",
            self.status,
            self.url,
            excerpt(&self.text)
        );
        self
    }

    pub fn assert_not_contains(&self, text: &str) -> &Self {
        assert!(
            !self.text.contains(text),
            "{} {}: `{text}` found in\n{}",
            self.status,
            self.url,
            excerpt(&self.text)
        );
        self
    }

    /// `count` elements match `selector`.
    pub fn assert_count(&self, selector: &str, count: usize) -> &Self {
        let n = self.html().select(selector).len();
        assert_eq!(
            n,
            count,
            "{} {}: `{selector}` matches {n} element(s)\n{}",
            self.status,
            self.url,
            excerpt(&self.text)
        );
        self
    }

    /// Some element matches `selector`.
    pub fn assert_selector(&self, selector: &str) -> &Self {
        assert!(
            !self.html().select(selector).is_empty(),
            "{} {}: nothing matches `{selector}`\n{}",
            self.status,
            self.url,
            excerpt(&self.text)
        );
        self
    }

    /// The first element matching `selector` has the text `text`
    /// (whitespace collapsed).
    pub fn assert_text(&self, selector: &str, text: &str) -> &Self {
        let found = self.select_text(selector);
        assert!(
            found.first().is_some_and(|t| t == text),
            "{} {}: `{selector}` has {found:?}, not {text:?}\n{}",
            self.status,
            self.url,
            excerpt(&self.text)
        );
        self
    }

    /// The queries the request ran (statement text and call site; never
    /// the bound values), as `engine dev` records them. Only the last
    /// request when redirects were followed.
    pub fn queries(&self) -> &[QueryRecord] {
        &self.queries
    }

    /// At most `n` queries ran.
    pub fn assert_queries_at_most(&self, n: usize) -> &Self {
        assert!(
            self.queries.len() <= n,
            "{} {}: {} queries, at most {n} expected:\n{}",
            self.status,
            self.url,
            self.queries.len(),
            list_queries(&self.queries)
        );
        self
    }

    /// No statement ran `times` times or more: what `engine dev` reports
    /// as N+1 (its default is 5; a test can be stricter, 2 is "never the
    /// same statement twice").
    pub fn assert_no_repeated_queries(&self, times: usize) -> &Self {
        let rep = engine_core::dev::repeated(&self.queries, times);
        assert!(
            rep.is_empty(),
            "{} {}: N+1, statements run {times} times or more: {rep:#?}\nall queries:\n{}",
            self.status,
            self.url,
            list_queries(&self.queries)
        );
        self
    }

    /// [`TestResponse::assert_no_repeated_queries`] at `engine dev`'s
    /// threshold, 5.
    pub fn assert_no_n_plus_one(&self) -> &Self {
        self.assert_no_repeated_queries(5)
    }

    /// The first form matching `selector`, as a browser would submit it:
    /// its fields with their values (hidden ones too: CSRF tokens), its
    /// `action` and `method`. Change fields with [`Form::set`].
    pub fn form(&self, selector: &str) -> Form {
        let doc = self.html();
        let f = doc.select(selector).into_iter().find(|e| e.tag() == "form");
        let f = f.unwrap_or_else(|| {
            panic!(
                "{}: no form matches `{selector}`\n{}",
                self.url,
                excerpt(&self.text)
            )
        });
        self.form_of(f)
    }

    /// The first form with a field named `field`.
    pub fn form_with(&self, field: &str) -> Form {
        let doc = self.html();
        let sel = format!("[name=\"{field}\"]");
        let f = doc
            .select("form")
            .into_iter()
            .find(|f| !f.select(&sel).is_empty())
            .unwrap_or_else(|| {
                panic!(
                    "{}: no form has a `{field}` field\n{}",
                    self.url,
                    excerpt(&self.text)
                )
            });
        self.form_of(f)
    }

    fn form_of(&self, f: Element<'_>) -> Form {
        let mut fields = Vec::new();
        for e in f.select("input, textarea, select") {
            let Some(name) = e.attr("name").filter(|n| !n.is_empty()) else {
                continue;
            };
            if e.attr("disabled").is_some() {
                continue;
            }
            let value = match e.tag() {
                "textarea" => e.text(),
                "select" => {
                    let opts = e.select("option");
                    let chosen = opts
                        .iter()
                        .find(|o| o.attr("selected").is_some())
                        .or(opts.first());
                    match chosen {
                        Some(o) => o.attr("value").map_or_else(|| o.text(), str::to_string),
                        None => continue,
                    }
                }
                _ => {
                    let ty = e.attr("type").unwrap_or("text").to_ascii_lowercase();
                    match ty.as_str() {
                        "submit" | "button" | "image" | "reset" | "file" => continue,
                        "checkbox" | "radio" if e.attr("checked").is_none() => continue,
                        "checkbox" | "radio" => e.attr("value").unwrap_or("on").to_string(),
                        _ => e.attr("value").unwrap_or("").to_string(),
                    }
                }
            };
            fields.push((name.to_string(), value));
        }
        let action = f
            .attr("action")
            .filter(|a| !a.is_empty())
            .map(|a| {
                if a.starts_with('/') || a.contains("://") {
                    a.to_string()
                } else {
                    // Relative to the page's folder.
                    let base = self.url.split('?').next().unwrap_or("/");
                    let dir = &base[..base.rfind('/').map_or(0, |i| i + 1)];
                    format!("{dir}{a}")
                }
            })
            .unwrap_or_else(|| self.url.clone());
        let method = match f.attr("method").map(str::to_ascii_lowercase).as_deref() {
            Some("post") => Method::POST,
            _ => Method::GET,
        };
        Form {
            client: self.client.clone(),
            action,
            method,
            fields,
        }
    }
}

fn list_queries(q: &[QueryRecord]) -> String {
    q.iter()
        .enumerate()
        .map(|(i, r)| {
            format!(
                "{:>3}. {}{}",
                i + 1,
                r.shape(),
                r.call_site()
                    .map(|c| format!("  ({c})"))
                    .unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A form read from a page (see [`TestResponse::form`]).
pub struct Form {
    client: Client,
    action: String,
    method: Method,
    fields: Vec<(String, String)>,
}

impl Form {
    /// Set field `name` (replacing every value it had; added if the form
    /// has no such field, as a script could).
    pub fn set(mut self, name: &str, value: &str) -> Self {
        let at = self.fields.iter().position(|(n, _)| n == name);
        self.fields.retain(|(n, _)| n != name);
        let at = at.unwrap_or(self.fields.len()).min(self.fields.len());
        self.fields
            .insert(at, (name.to_string(), value.to_string()));
        self
    }

    /// Leave field `name` out.
    pub fn remove(mut self, name: &str) -> Self {
        self.fields.retain(|(n, _)| n != name);
        self
    }

    /// The value of field `name`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Where it is sent.
    pub fn action(&self) -> &str {
        &self.action
    }

    /// Send it as the browser would (redirects followed).
    pub async fn submit(self) -> TestResponse {
        self.request().await
    }

    /// The request that sends it, to change before it is made
    /// (`.no_redirects()`, a header).
    pub fn request(self) -> Request {
        let body = urlencode(&self.fields);
        if self.method == Method::GET {
            let sep = if self.action.contains('?') { '&' } else { '?' };
            return self.client.get(&format!("{}{sep}{body}", self.action));
        }
        self.client
            .request(self.method, &self.action)
            .body(body.into_bytes(), "application/x-www-form-urlencoded")
    }
}

// ----- live streams ----------------------------------------------------------------

/// An open event stream (see [`Client::live`]).
pub struct LiveStream {
    body: Body,
    buf: String,
}

/// One server-sent event.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveEvent {
    pub id: Option<String>,
    /// `live` (a change or a message: see `data`), `reset`, `bye`.
    pub event: String,
    pub data: String,
}

impl LiveEvent {
    /// The data as JSON (`{"kind":"change","tag":"c:note"}`, or
    /// `"kind":"message"` with the `payload`).
    pub fn json(&self) -> Json {
        serde_json::from_str(&self.data).unwrap_or(Json::Null)
    }
}

impl LiveStream {
    /// The next event (comments and `retry:` lines skipped), or `None`
    /// when none came `within` (or the stream ended).
    pub async fn next(&mut self, within: Duration) -> Option<LiveEvent> {
        tokio::time::timeout(within, self.next_event())
            .await
            .ok()
            .flatten()
    }

    /// The next event, which must be `event` (`live` for changes and
    /// messages) and come within 10 s.
    pub async fn expect(&mut self, event: &str) -> LiveEvent {
        let e = self
            .next(Duration::from_secs(10))
            .await
            .unwrap_or_else(|| panic!("no `{event}` event within 10 s"));
        assert_eq!(e.event, event, "{e:?}");
        e
    }

    async fn next_event(&mut self) -> Option<LiveEvent> {
        loop {
            if let Some(end) = self.buf.find("\n\n") {
                let block: String = self.buf.drain(..end + 2).collect();
                let mut ev = LiveEvent {
                    id: None,
                    event: "message".into(),
                    data: String::new(),
                };
                let mut any = false;
                for line in block.lines() {
                    if let Some(v) = line.strip_prefix("id:") {
                        ev.id = Some(v.trim_start().to_string());
                        any = true;
                    } else if let Some(v) = line.strip_prefix("event:") {
                        ev.event = v.trim_start().to_string();
                        any = true;
                    } else if let Some(v) = line.strip_prefix("data:") {
                        if !ev.data.is_empty() {
                            ev.data.push('\n');
                        }
                        ev.data.push_str(v.trim_start());
                        any = true;
                    }
                }
                if any && (!ev.data.is_empty() || ev.event != "message") {
                    return Some(ev);
                }
                continue;
            }
            let frame = std::future::poll_fn(|cx| Pin::new(&mut self.body).poll_frame(cx)).await?;
            let Ok(frame) = frame else { return None };
            if let Ok(data) = frame.into_data() {
                self.buf.push_str(&String::from_utf8_lossy(&data));
            }
        }
    }
}

// ----- factories ----------------------------------------------------------------

/// A row or item being made (see [`TestApp::factory`]): set what the test
/// cares about, the rest gets valid defaults.
#[must_use = "a factory makes nothing until `create`"]
pub struct Factory {
    s: Arc<Shared>,
    name: String,
    values: Map<String, Json>,
    #[cfg(feature = "content")]
    status: Option<engine_content::store::Status>,
    #[cfg(feature = "content")]
    slug: Option<String>,
}

impl Factory {
    /// Set field `name` (a content field, or what the site's factory reads
    /// with `cx.get(name)`).
    pub fn set(mut self, name: &str, value: impl Into<Json>) -> Self {
        self.values.insert(name.to_string(), value.into());
        self
    }

    /// A content item as a draft (factories publish content items by
    /// default: most tests look at pages).
    #[cfg(feature = "content")]
    pub fn draft(mut self) -> Self {
        self.status = Some(engine_content::store::Status::Draft);
        self
    }

    /// A content item's slug (made from its title otherwise).
    #[cfg(feature = "content")]
    pub fn slug(mut self, slug: &str) -> Self {
        self.slug = Some(slug.to_string());
        self
    }

    fn next_seq(&self) -> u64 {
        let mut m = self.s.seqs.lock().unwrap_or_else(|p| p.into_inner());
        let n = m.entry(self.name.clone()).or_insert(0);
        *n += 1;
        *n
    }

    /// Make it: the site's factory's JSON, or the content item (`id`,
    /// `slug`, `status`, `fields`...). Panics when it is not valid (the
    /// store's validation error says why).
    pub async fn create(self) -> Json {
        self.try_create()
            .await
            .unwrap_or_else(|e| panic!("factory: {e:#}"))
    }

    /// Make `n` of them (each with its own sequence number).
    pub async fn create_many(self, n: usize) -> Vec<Json> {
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(
                Factory {
                    s: self.s.clone(),
                    name: self.name.clone(),
                    values: self.values.clone(),
                    #[cfg(feature = "content")]
                    status: self.status,
                    #[cfg(feature = "content")]
                    slug: None,
                }
                .create()
                .await,
            );
        }
        out
    }

    /// [`Factory::create`] returning the error.
    pub fn try_create(self) -> Pin<Box<dyn Future<Output = Result<Json>> + Send>> {
        Box::pin(async move {
            let seq = self.next_seq();
            let registered = crate::app::registry()
                .server
                .factories
                .iter()
                .find(|(n, _)| *n == self.name)
                .map(|(_, f)| f.clone());
            if let Some(f) = registered {
                return f(FactoryContext {
                    db: self.s.db.clone(),
                    seq,
                    values: self.values,
                })
                .await
                .with_context(|| format!("factory `{}`", self.name));
            }
            #[cfg(feature = "content")]
            if let Some(store) = &self.s.store
                && store.registry().get(&self.name).is_some()
            {
                return content_item(
                    &self.s,
                    store,
                    &self.name,
                    seq,
                    self.values,
                    self.status,
                    self.slug,
                )
                .await;
            }
            anyhow::bail!(
                "no factory `{}`: not a content type of the site, and the app registers none \
                 (App::factory)",
                self.name
            )
        })
    }
}

/// A valid item of content type `ty`: the values given, a value for every
/// other required field (and the title), through the store the admin uses.
#[cfg(feature = "content")]
async fn content_item(
    s: &Arc<Shared>,
    store: &engine_content::store::Store,
    ty: &str,
    seq: u64,
    values: Map<String, Json>,
    status: Option<engine_content::store::Status>,
    slug: Option<String>,
) -> Result<Json> {
    use engine_content::types::FieldKind;
    let t = store.registry().require(ty)?.clone();
    let mut ch = engine_content::store::Changes {
        slug,
        status,
        ..Default::default()
    };
    for f in &t.fields {
        if let Some(v) = values.get(&f.name) {
            ch.fields.push((f.name.clone(), v.clone()));
            continue;
        }
        let is_title = t.title_field.as_deref() == Some(f.name.as_str())
            || t.slug_from.as_deref() == Some(f.name.as_str());
        if !(f.required || is_title) {
            continue;
        }
        let label = f.label.clone().unwrap_or_else(|| {
            let mut c = f.name.replace('_', " ");
            if let Some(first) = c.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            c
        });
        let fit = |s: String| match f.max_length {
            Some(m) => s.chars().take(m).collect(),
            None => s,
        };
        let v = match f.kind {
            FieldKind::Text => Json::String(fit(format!("{label} {seq}"))),
            FieldKind::Markdown => Json::String(fit(format!("{label} {seq}."))),
            FieldKind::Integer => {
                let n = (seq as i64).max(f.min.unwrap_or(i64::MIN));
                Json::from(n.min(f.max.unwrap_or(i64::MAX)))
            }
            FieldKind::Boolean => Json::Bool(false),
            FieldKind::Date => Json::String("2026-01-01".into()),
            FieldKind::Url => Json::String(fit(format!("https://example.org/{seq}"))),
            FieldKind::Select | FieldKind::Token => match f.options.first() {
                Some(o) => Json::String(o.clone()),
                None => continue,
            },
            FieldKind::Terms => Json::from(vec![format!("{label} {seq}")]),
            FieldKind::Blocks => Json::Array(Vec::new()),
            FieldKind::Relation => {
                let to = f.to.clone().unwrap_or_default();
                let item = Factory {
                    s: s.clone(),
                    name: to,
                    values: Map::new(),
                    status: Some(engine_content::store::Status::Published),
                    slug: None,
                }
                .try_create()
                .await?;
                item["id"].clone()
            }
            FieldKind::Media => anyhow::bail!(
                "{ty}.{}: a required media field needs a value (`.set(\"{}\", <media id>)`)",
                f.name,
                f.name
            ),
        };
        ch.fields.push((f.name.clone(), v));
    }
    for k in values.keys() {
        if t.field(k).is_none() {
            anyhow::bail!("{ty} has no field `{k}`");
        }
    }
    let item = store
        .create(ty, &ch, &engine_content::store::Actor::system("factory"))
        .await
        .map_err(|e| anyhow::anyhow!("{ty}: {e}"))?;
    Ok(serde_json::to_value(item)?)
}

/// Who the audit log says made the test's accounts.
#[cfg(feature = "auth")]
fn tester() -> engine_lifecycle::Actor {
    engine_lifecycle::Actor::cli(Some("engine test".into()))
}

/// Register the software passkeys `[auth] admin_passkeys` asks of
/// `user` (none unless they are an administrator), and at least `min`,
/// then confirm a recovery code set when the backup step is due (D008),
/// so test accounts pass the admin's gate and sign in like real ones.
#[cfg(feature = "auth")]
async fn enrol_passkeys(
    auth: &engine_auth::Auth,
    user: engine_auth::User,
    min: i64,
) -> (
    engine_auth::User,
    Vec<engine_auth::webauthn::softkey::SoftKey>,
) {
    let access = auth.access(&user).await.expect("access");
    let need = auth.passkeys_required(access.is_privileged()).max(min);
    if need == 0 {
        return (user, Vec::new());
    }
    let origin = auth.relying_party().expect("relying party").origin;
    let mut keys = Vec::new();
    for _ in 0..need {
        let opts = auth.passkey_creation_options(&user).await.expect("options");
        let mut key = engine_auth::webauthn::softkey::SoftKey::new();
        let answer = key.create(&opts, &origin);
        auth.add_passkey(&user, &answer, "Test passkey", &tester())
            .await
            .unwrap_or_else(|e| panic!("passkey for {}: {e}", user.email));
        keys.push(key);
    }
    let user = auth.user(user.id).await.expect("user").expect("user");
    if !auth.backup_step_due(&user, access.is_admin()) {
        return (user, keys);
    }
    let codes = auth
        .new_recovery_codes(user.id, &tester())
        .await
        .expect("codes");
    assert!(
        auth.confirm_recovery_code(user.id, &codes[0])
            .await
            .expect("confirm")
    );
    (auth.user(user.id).await.expect("user").expect("user"), keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_are_kept_replaced_and_removed() {
        let mut j = Jar::default();
        let mut h = HeaderMap::new();
        h.append(header::SET_COOKIE, "a=1; Path=/; HttpOnly".parse().unwrap());
        h.append(
            header::SET_COOKIE,
            "b=2; Path=/admin/; Secure".parse().unwrap(),
        );
        j.store(&h);
        assert_eq!(j.header("/").as_deref(), Some("a=1"));
        assert_eq!(j.header("/admin/x").as_deref(), Some("a=1; b=2"));
        let mut h = HeaderMap::new();
        h.append(header::SET_COOKIE, "a=3; Path=/".parse().unwrap());
        h.append(
            header::SET_COOKIE,
            "b=; Path=/admin/; Max-Age=0".parse().unwrap(),
        );
        j.store(&h);
        assert_eq!(j.header("/admin/").as_deref(), Some("a=3"));
    }

    #[test]
    fn form_bodies_are_encoded_like_a_browser() {
        let p = vec![
            ("q".to_string(), "a b&c=d/é".to_string()),
            ("_csrf".to_string(), "x".to_string()),
        ];
        assert_eq!(urlencode(&p), "q=a+b%26c%3Dd%2F%C3%A9&_csrf=x");
    }
}
