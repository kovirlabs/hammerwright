//! Build mode: render every `build` route to the output folder.
//!
//! The build renders into a staging folder next to the output and swaps it
//! in at the end as a new generation ([`crate::generations`]: one rename of
//! the output link), so a failed build leaves the previous output untouched
//! and readers on every node see the old or the new output whole. An
//! existing output folder is only replaced if an earlier `engine build` made
//! it (it holds `.engine-manifest.json`) or it is empty.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use minijinja::Value;
use minijinja::context;
use serde::Serialize;

use crate::config::{RenderMode, SiteConfig};
use crate::content::Content;
use crate::routes::{self, Route, RouteSource};
use crate::tags::{self, CacheTag};
use crate::templates::{self, page_value};
use crate::ui::UiProviders;

/// Marker and tag index written into every build output.
pub const MANIFEST: &str = ".engine-manifest.json";

#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    /// Output folder; defaults to `[site] output` inside the site folder.
    pub output: Option<PathBuf>,
    /// Include pages with `draft = true`.
    pub drafts: bool,
    /// Render threads; `None` = `ENGINE_BUILD_JOBS`, else one per CPU this
    /// process may use.
    pub jobs: Option<usize>,
}

/// Environment variable: number of render threads for `engine build`.
pub const JOBS_ENV: &str = "ENGINE_BUILD_JOBS";
/// Environment variable: `1` pins each render thread to its own CPU (see
/// [`render_parallel`]).
pub const PIN_ENV: &str = "ENGINE_BUILD_PIN_CPUS";

/// Environment variable: `0` makes `engine build` write no pre-compressed
/// copies. A measuring switch (what the copies cost a build), not a site
/// setting: the next publish of a page writes its copies again.
pub const PRECOMPRESS_ENV: &str = "ENGINE_BUILD_PRECOMPRESS";

fn build_precompresses() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var(PRECOMPRESS_ENV).map_or(true, |v| v.trim() != "0"))
}

/// How many threads a build renders with.
pub fn build_jobs(opts: &BuildOptions) -> usize {
    opts.jobs
        .or_else(|| std::env::var(JOBS_ENV).ok()?.trim().parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
        .clamp(1, 64)
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderedRoute {
    pub path: String,
    pub output: PathBuf,
    pub template: String,
    pub mode: RenderMode,
    /// Cache tags the render recorded.
    pub tags: Vec<String>,
    /// SHA-256 (hex) of the bytes written, for the publish tag index (so it
    /// does not read every page back). Not in the manifest.
    #[serde(skip)]
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct BuildReport {
    pub output: PathBuf,
    pub routes: Vec<RenderedRoute>,
    pub static_files: usize,
    pub warnings: Vec<String>,
    pub elapsed: Duration,
}

#[derive(Serialize)]
struct Manifest<'a> {
    engine: &'static str,
    routes: &'a [RenderedRoute],
}

/// Hooks a feature crate uses to add data-backed routes, template
/// functions and built-in templates (components) without core depending on
/// it: `content` (pattern routes, `list_items()`...), `auth` (account
/// components), `forms` (`form()` and the form components).
///
/// Calls happen inside a synchronous render, on a thread that may block (the
/// publish pipeline renders in `spawn_blocking`).
pub trait SiteExtension: Send + Sync {
    /// Add template functions, filters and globals.
    fn extend_env(&self, env: &mut minijinja::Environment<'static>);

    /// Expand the pattern route `cfg.routes[index]` (one with `type` or
    /// `taxonomy`) into every page it currently has.
    fn expand(&self, cfg: &SiteConfig, index: usize) -> Result<Vec<DynamicPage>> {
        let _ = (cfg, index);
        Ok(Vec::new())
    }

    /// Resolve one concrete page of the pattern route `cfg.routes[index]`
    /// from its path parameters, or `None` if nothing (published) matches.
    fn resolve(
        &self,
        cfg: &SiteConfig,
        index: usize,
        params: &BTreeMap<String, String>,
    ) -> Result<Option<DynamicPage>> {
        let _ = (cfg, index, params);
        Ok(None)
    }

    /// Whether this extension makes the pages of pattern and list routes
    /// (the `content` feature).
    fn handles_dynamic_routes(&self) -> bool {
        false
    }

    /// Built-in templates (e.g. `components/login_form.html`) searched after
    /// the site's `templates/` and before core's own.
    fn template_dirs(&self) -> Vec<&'static include_dir::Dir<'static>> {
        Vec::new()
    }

    /// A whole-site render starts (`engine build`, a full rebuild): data
    /// may be bulk-loaded once instead of queried per page, until
    /// [`SiteExtension::end_bulk`].
    fn begin_bulk(&self) -> Result<()> {
        Ok(())
    }

    /// The whole-site render ended (also after a failure).
    fn end_bulk(&self) {}
}

/// Several extensions as one (content plus the components of `auth`,
/// `forms`...). Pattern routes come from the first that resolves them.
#[derive(Clone, Default)]
pub struct Extensions(pub Vec<Arc<dyn SiteExtension>>);

impl Extensions {
    /// `None` when empty.
    pub fn into_option(self) -> Option<Arc<dyn SiteExtension>> {
        match self.0.len() {
            0 => None,
            1 => self.0.into_iter().next(),
            _ => Some(Arc::new(self)),
        }
    }
}

impl SiteExtension for Extensions {
    fn extend_env(&self, env: &mut minijinja::Environment<'static>) {
        for e in &self.0 {
            e.extend_env(env);
        }
    }

    fn expand(&self, cfg: &SiteConfig, index: usize) -> Result<Vec<DynamicPage>> {
        let mut all = Vec::new();
        for e in self.0.iter().filter(|e| e.handles_dynamic_routes()) {
            all.extend(e.expand(cfg, index)?);
        }
        Ok(all)
    }

    fn resolve(
        &self,
        cfg: &SiteConfig,
        index: usize,
        params: &BTreeMap<String, String>,
    ) -> Result<Option<DynamicPage>> {
        for e in self.0.iter().filter(|e| e.handles_dynamic_routes()) {
            if let Some(p) = e.resolve(cfg, index, params)? {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    fn handles_dynamic_routes(&self) -> bool {
        self.0.iter().any(|e| e.handles_dynamic_routes())
    }

    fn template_dirs(&self) -> Vec<&'static include_dir::Dir<'static>> {
        self.0.iter().flat_map(|e| e.template_dirs()).collect()
    }

    fn begin_bulk(&self) -> Result<()> {
        for e in &self.0 {
            e.begin_bulk()?;
        }
        Ok(())
    }

    fn end_bulk(&self) {
        for e in &self.0 {
            e.end_bulk();
        }
    }
}

/// Ends a bulk render when dropped (see [`Renderer::bulk`]).
pub struct BulkGuard<'a>(Option<&'a Arc<dyn SiteExtension>>);

impl Drop for BulkGuard<'_> {
    fn drop(&mut self) {
        if let Some(e) = self.0 {
            e.end_bulk();
        }
    }
}

/// One page of a pattern route, as an extension produces it.
#[derive(Debug, Clone)]
pub struct DynamicPage {
    /// Normalised URL path, e.g. `/articles/hello/`.
    pub path: String,
    /// What templates see as `page`. A minijinja value, so rendered HTML
    /// (sanitised Markdown fields) keeps its *safe* mark and needs no
    /// `| safe` in templates.
    pub page: Value,
    /// Tags of the data the page was made from (e.g. `i:article:3`).
    pub tags: Vec<CacheTag>,
    /// What templates see as `listing` (one page of a paginated list).
    pub listing: Option<Value>,
    /// The page's language and versions, on a multilingual site.
    pub locale: Option<crate::i18n::PageLocale>,
}

/// Load and validate a site's `site.toml`.
pub fn load_config(site_dir: &Path) -> Result<(SiteConfig, Vec<String>)> {
    let path = site_dir.join("site.toml");
    if !path.is_file() {
        bail!(
            "no site.toml in {} (create a site with `engine new <name>`, or pass --site)",
            site_dir.display()
        );
    }
    let cfg = SiteConfig::load(&path)?;
    let warnings = cfg.validate()?;
    crate::limits::configure(
        &cfg.limits,
        crate::limits::SectionOverrides::from_site(&cfg)?,
    );
    Ok((cfg, warnings))
}

/// The output folder a build of `site_dir` writes to.
pub fn output_dir(site_dir: &Path, cfg: &SiteConfig, opts: &BuildOptions) -> PathBuf {
    opts.output
        .clone()
        .unwrap_or_else(|| site_dir.join(&cfg.site.output))
}

/// Everything needed to render any route of a site: config, Markdown
/// content, the template environment and the route table. `engine build`
/// uses it once; the publish pipeline keeps one alive and renders single
/// routes on demand.
pub struct Renderer {
    /// The components' assets, and what their catalogue is read from.
    component_assets: Vec<crate::components::AssetFile>,
    component_sources: Arc<crate::components::Sources>,
    cfg: SiteConfig,
    warnings: Vec<String>,
    content: Arc<Content>,
    env: minijinja::Environment<'static>,
    globals: Globals,
    ui: UiProviders,
    site_templates: Option<PathBuf>,
    template_dirs: Vec<&'static include_dir::Dir<'static>>,
    ext: Option<Arc<dyn SiteExtension>>,
    fragments: Option<Arc<crate::fragments::FragmentCache>>,
    /// Hashed URLs of `static/` files (the `asset()` template function).
    static_assets: Arc<crate::assets::StaticAssets>,
    /// [`Self::static_routes`], made once: they depend only on what this
    /// renderer loaded (a change of templates or content loads a new one).
    static_routes: std::sync::OnceLock<Vec<Route>>,
    /// The site's languages and catalogues.
    i18n: Arc<crate::i18n::I18n>,
}

impl Renderer {
    /// Load a site. `ext` adds pattern routes and template functions.
    pub fn load(
        site_dir: &Path,
        drafts: bool,
        ext: Option<Arc<dyn SiteExtension>>,
    ) -> Result<Self> {
        let (cfg, mut warnings) = load_config(site_dir)?;
        warnings.extend(templates::lint_site_templates(&site_dir.join("templates")));
        if !ext.as_ref().is_some_and(|e| e.handles_dynamic_routes())
            && let Some(r) = cfg.routes.iter().find(|r| r.is_dynamic())
        {
            bail!(
                "route `{}` needs the site's database (the `content` feature), which this \
                 command did not connect",
                r.path
            );
        }
        let i18n = Arc::new(crate::i18n::I18n::for_site(&cfg, Some(site_dir)));
        let content = Arc::new(Content::load_in(site_dir, drafts, Some(&i18n.locales))?);
        let ui = UiProviders::from_config(&cfg.ui)?;
        let tdir = site_dir.join("templates");
        let site_templates = tdir.is_dir().then_some(tdir);
        #[allow(unused_mut)]
        let mut template_dirs: Vec<&'static include_dir::Dir<'static>> =
            ext.as_ref().map(|e| e.template_dirs()).unwrap_or_default();
        #[cfg(feature = "request")]
        template_dirs.push(&templates::BUILTIN_APP);
        let catalogue = Arc::new(
            crate::components::Catalogue::load(&template_dirs, site_templates.as_deref())
                .map_err(|e| anyhow::anyhow!("{e}"))?,
        );
        let mut env = templates::environment(
            site_templates.clone(),
            content.clone(),
            cfg.site.base_url.clone(),
            template_dirs.clone(),
            catalogue.clone(),
        );
        #[cfg(feature = "request")]
        let fragments = cfg
            .cache
            .fragments
            .then(|| Arc::new(crate::fragments::FragmentCache::new(&cfg.cache)));
        #[cfg(not(feature = "request"))]
        let fragments = None;
        env.add_function("fragment", crate::fragments::fragment_fn(fragments.clone()));
        let static_dir = site_dir.join("static");
        let static_assets = Arc::new(crate::assets::StaticAssets::new(
            static_dir.is_dir().then_some(static_dir),
        ));
        let sa = static_assets.clone();
        env.add_function(
            "asset",
            move |url: String| -> Result<String, minijinja::Error> {
                sa.url(&url)
                    .map_err(|e| minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, e))
            },
        );
        crate::i18n::register(&mut env, crate::i18n::Source::Site(i18n.clone()));
        crate::seo::register(&mut env, &cfg, &i18n.locales);
        #[cfg(feature = "request")]
        crate::appui::register(&mut env);
        if let Some(ext) = &ext {
            ext.extend_env(&mut env);
        }
        let globals = Globals::new(&cfg, &ui, &static_assets, &i18n.locales);
        Ok(Renderer {
            component_assets: catalogue.assets().to_vec(),
            component_sources: catalogue.sources(),
            cfg,
            warnings,
            content,
            env,
            globals,
            ui,
            site_templates,
            template_dirs,
            ext,
            fragments,
            static_assets,
            static_routes: std::sync::OnceLock::new(),
            i18n,
        })
    }

    /// The site's languages and catalogues.
    pub fn i18n(&self) -> &Arc<crate::i18n::I18n> {
        &self.i18n
    }

    /// Start a whole-site render: extensions may bulk-load their data until
    /// the guard is dropped.
    pub fn bulk(&self) -> Result<BulkGuard<'_>> {
        if let Some(e) = &self.ext {
            e.begin_bulk()?;
        }
        Ok(BulkGuard(self.ext.as_ref()))
    }

    /// The fragment cache of `request` renders (none in builds without
    /// `request`, or with `[cache] fragments = false`).
    pub fn fragments(&self) -> Option<&Arc<crate::fragments::FragmentCache>> {
        self.fragments.as_ref()
    }

    /// Render a template that is not a route (an engine page in the site's
    /// layout), with the site globals plus `ctx`.
    pub fn render_template(&self, name: &str, ctx: &Value) -> Result<(String, Vec<CacheTag>)> {
        let g = &self.globals;
        let (out, tags) = tags::collect(|| {
            self.env.get_template(name).and_then(|t| {
                t.render(merge(
                    context! { site => g.site.clone(), ui => g.ui.clone(), engine => g.engine.clone() },
                    ctx.clone(),
                ))
            })
        });
        Ok((
            crate::components::dedup_assets(out.map_err(template_error)?),
            tags.into_vec(),
        ))
    }

    /// Render one page of a pattern route that the extension did not
    /// resolve by path (e.g. a draft for preview), as a `request` render.
    pub fn render_dynamic(
        &self,
        index: usize,
        page: DynamicPage,
        extra: &Value,
    ) -> Result<(String, Vec<CacheTag>)> {
        let mut route = self.dynamic_route(index, page)?;
        route.mode = RenderMode::Request;
        self.render_with(&route, extra)
    }

    pub fn config(&self) -> &SiteConfig {
        &self.cfg
    }

    /// Config warnings from loading.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn content(&self) -> &Content {
        &self.content
    }

    /// Routes from Markdown files and plain `[[routes]]` (no database).
    pub fn static_routes(&self) -> Result<Vec<Route>> {
        Ok(self.static_routes_ref()?.to_vec())
    }

    /// The static routes, built at the first call (each request resolving
    /// its path used to build them all, checking template files on disk).
    fn static_routes_ref(&self) -> Result<&[Route]> {
        if let Some(r) = self.static_routes.get() {
            return Ok(r);
        }
        let built = self.build_static_routes()?;
        Ok(self.static_routes.get_or_init(|| built))
    }

    fn build_static_routes(&self) -> Result<Vec<Route>> {
        let site_templates = self.site_templates.clone();
        let dirs = self.template_dirs.clone();
        routes::build_routes_in(
            &self.cfg,
            &self.content,
            &|name| templates::resolve_in(site_templates.as_deref(), &dirs, name).is_some(),
            Some(&self.i18n.locales),
        )
    }

    /// Every route, with pattern routes expanded by the extension.
    pub fn routes(&self) -> Result<Vec<Route>> {
        let mut all = self.static_routes()?;
        if let Some(ext) = &self.ext {
            for (i, rc) in self.cfg.routes.iter().enumerate() {
                if !rc.is_dynamic() {
                    continue;
                }
                for page in ext.expand(&self.cfg, i)? {
                    all.push(self.dynamic_route(i, page)?);
                }
            }
        }
        routes::check_collisions(&mut all)?;
        Ok(all)
    }

    fn dynamic_route(&self, index: usize, page: DynamicPage) -> Result<Route> {
        let rc = &self.cfg.routes[index];
        let path = routes::normalize_path(&page.path);
        routes::check_route_path(&path)
            .with_context(|| format!("page `{path}` of route `{}`", rc.path))?;
        Ok(Route {
            output: routes::output_file(&path),
            path,
            template: rc.template.clone().unwrap_or_default(),
            mode: self.cfg.effective_mode(rc.mode),
            source: RouteSource::Dynamic {
                route: index,
                page: page.page,
                tags: page.tags,
                listing: page.listing,
            },
            title: rc.title.clone(),
            description: rc.description.clone(),
            listing: None,
            locale: page.locale,
        })
    }

    /// Find the route for one URL path without expanding every pattern
    /// route: static routes first, then pattern routes by their parameters.
    pub fn resolve_path(&self, path: &str) -> Result<Option<Route>> {
        let path = routes::normalize_path(path);
        if routes::check_route_path(&path).is_err() {
            return Ok(None);
        }
        if let Some(r) = self.static_routes_ref()?.iter().find(|r| r.path == path) {
            return Ok(Some(r.clone()));
        }
        let Some(ext) = &self.ext else {
            return Ok(None);
        };
        // On a multilingual site a pattern is matched against the path
        // without its language's prefix, and the language goes to the
        // extension as the `locale` parameter.
        let locales = &self.i18n.locales;
        let (locale, rest) = if locales.is_multilingual() {
            match locales.split(&path) {
                (Some(l), rest) => (Some(l), rest),
                (None, _) => return Ok(None),
            }
        } else {
            (None, path.as_str())
        };
        for (i, rc) in self.cfg.routes.iter().enumerate() {
            if !rc.is_dynamic() {
                continue;
            }
            let pattern = match locale {
                Some(l) => locales
                    .split(&routes::localised_path(rc, locales, l))
                    .1
                    .to_string(),
                None => routes::normalize_path(&rc.path),
            };
            let mut params = if rc.list.is_some() {
                match routes::match_list_page(&pattern, rest) {
                    Some(n) => BTreeMap::from([("page".to_string(), n.to_string())]),
                    None => continue,
                }
            } else {
                match routes::match_pattern(&pattern, rest) {
                    Some(p) => p,
                    None => continue,
                }
            };
            if let Some(l) = locale {
                params.insert("locale".into(), l.tag.to_string());
            }
            if let Some(page) = ext.resolve(&self.cfg, i, &params)? {
                let route = self.dynamic_route(i, page)?;
                // A page only lives at its canonical path (e.g. an `{id}`
                // route reached through `/articles/007/`).
                if route.path == path {
                    return Ok(Some(route));
                }
            }
        }
        // Wildcard `request` routes (`/account/*`): longest prefix wins.
        let wild = self
            .cfg
            .routes
            .iter()
            .enumerate()
            .filter(|(_, rc)| rc.template.is_some())
            .filter_map(|(i, rc)| Some((i, rc, rc.wildcard_prefix()?)))
            .filter(|(_, _, prefix)| path.starts_with(prefix))
            .max_by_key(|(_, _, prefix)| prefix.len());
        if let Some((i, rc, _)) = wild {
            return Ok(Some(Route {
                output: routes::output_file(&path),
                path,
                template: rc.template.clone().unwrap_or_default(),
                mode: self.cfg.effective_mode(rc.mode),
                source: RouteSource::Explicit(i),
                title: rc.title.clone(),
                description: rc.description.clone(),
                listing: None,
                locale: None,
            }));
        }
        Ok(None)
    }

    /// The `[[routes]]` entry a route came from, if any.
    pub fn route_config(&self, route: &Route) -> Option<&crate::config::RouteConfig> {
        match &route.source {
            RouteSource::Explicit(i) | RouteSource::Dynamic { route: i, .. } => {
                self.cfg.routes.get(*i)
            }
            RouteSource::Content(_) => self
                .cfg
                .routes
                .iter()
                .find(|r| routes::normalize_path(&r.path) == route.path),
        }
    }

    /// Render one route to be written (a build, a publish): the HTML, its
    /// cache tags and the social cards it asked for ([`crate::cards`]).
    pub fn render_for_publish(
        &self,
        route: &Route,
    ) -> Result<(String, Vec<CacheTag>, Vec<crate::cards::Request>)> {
        let (r, cards) = crate::cards::collect(|| self.render(route));
        let (html, tags) = r?;
        Ok((html, tags, cards))
    }

    /// Render one route. Returns the HTML and the cache tags it recorded.
    pub fn render(&self, route: &Route) -> Result<(String, Vec<CacheTag>)> {
        render_route(
            &self.env,
            &self.globals,
            &self.content,
            &self.cfg,
            route,
            None,
        )
    }

    /// Render one route for a single request (`request` mode), with extra
    /// context values merged in (e.g. `user`, `request`). The result is
    /// never written to disk.
    pub fn render_with(&self, route: &Route, extra: &Value) -> Result<(String, Vec<CacheTag>)> {
        render_route(
            &self.env,
            &self.globals,
            &self.content,
            &self.cfg,
            route,
            Some(extra),
        )
    }

    /// The site's 404 page.
    pub fn render_404(&self) -> Result<String> {
        let g = &self.globals;
        self.env
            .get_template("404.html")
            .and_then(|t| {
                t.render(context! {
                    site => g.site.clone(),
                    ui => g.ui.clone(),
                    engine => g.engine.clone(),
                    page => context! { title => "Page not found", url => "/404.html" },
                })
            })
            .map(crate::components::dedup_assets)
            .map_err(template_error)
    }

    /// Engine-served assets (TagBrush, TagAction, theme CSS, licences, and
    /// the scripts and stylesheets of the compiled components).
    pub fn ui_assets(&self) -> Vec<(String, Vec<u8>)> {
        let mut v = self.ui.assets();
        v.extend(
            self.component_assets
                .iter()
                .map(|a| (a.path.clone(), a.body.to_vec())),
        );
        v
    }

    /// The files of the site's `static/` folder to publish: each under its
    /// own name and its content-hashed name (what `asset()` links to). Given
    /// to `f` one at a time.
    pub fn for_each_static_file(
        &self,
        mut f: impl FnMut(&Path, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let Some(dir) = self.static_assets.dir() else {
            return Ok(());
        };
        walk_static(dir, |rel, body| {
            f(rel, body)?;
            f(&crate::assets::hashed_rel(rel, body), body)
        })
    }

    /// The component catalogue of this build and site, read again.
    pub fn catalogue(&self) -> Result<crate::components::Catalogue> {
        crate::components::Catalogue::read(self.component_sources.clone())
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

/// Build a site.
pub fn build_site(site_dir: &Path, opts: &BuildOptions) -> Result<BuildReport> {
    build_site_with(site_dir, opts, None)
}

/// Build a site with an extension (pattern routes from the database).
pub fn build_site_with(
    site_dir: &Path,
    opts: &BuildOptions,
    ext: Option<Arc<dyn SiteExtension>>,
) -> Result<BuildReport> {
    use crate::timings::{phase, time};
    let started = Instant::now();
    let renderer = time("load templates", || {
        Renderer::load(site_dir, opts.drafts, ext)
    })?;
    let cfg = renderer.config().clone();
    let warnings = renderer.warnings().to_vec();
    let output = output_dir(site_dir, &cfg, opts);
    let bulk = time("preload content", || renderer.bulk())?;
    let route_table = time("route table", || renderer.routes())?;

    let staging = staging_dir(&output)?;
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .with_context(|| format!("removing stale {}", staging.display()))?;
    }
    // The floor refuses a build before it adds anything, so a full disk
    // is told as the floor's refusal, never as the system's ENOSPC (D033).
    crate::storage::admit(&staging, 1)?;
    std::fs::create_dir_all(&staging).with_context(|| format!("creating {}", staging.display()))?;

    let result = (|| -> Result<(Vec<RenderedRoute>, usize, Vec<String>)> {
        let p = phase("static files");
        let static_files = copy_static(&site_dir.join("static"), &staging, &output)?;
        for (path, body) in renderer.ui_assets() {
            write_published(
                &staging,
                &output,
                Path::new(path.trim_start_matches('/')),
                &body,
            )?;
        }
        drop(p);

        // `request` routes render per request and are never written.
        let todo: Vec<&Route> = route_table
            .iter()
            .filter(|r| r.mode != RenderMode::Request)
            .collect();
        let (rendered, failed) = time("render and write pages", || {
            render_parallel(&renderer, &todo, &staging, &output, build_jobs(opts))
        })?;

        let _p = phase("404, sitemap, manifest");
        // 404 page (not a route: no sitemap entry, no tags kept).
        let not_found = renderer.render_404()?;
        write_published(
            &staging,
            &output,
            Path::new("404.html"),
            not_found.as_bytes(),
        )?;

        // Every language under a prefix: `/` is a language chooser. The
        // engine answers `/` itself with a redirect to the visitor's
        // language; a plain web server serves this page, which sends the
        // browser to the default language and names the others.
        let locales = &renderer.i18n().locales;
        if locales.is_multilingual()
            && !locales.default().prefix.is_empty()
            && !rendered.iter().any(|r| r.path == "/")
        {
            write_published(
                &staging,
                &output,
                Path::new("index.html"),
                language_chooser(&cfg, locales).as_bytes(),
            )?;
        }
        // security.txt for every site, unless the site ships its own.
        if !staging.join(crate::securitytxt::PATH).exists() {
            let txt = crate::securitytxt::render(
                &cfg.security,
                &cfg.site.base_url,
                jiff::Timestamp::now(),
            );
            write_published(
                &staging,
                &output,
                Path::new(crate::securitytxt::PATH),
                txt.as_bytes(),
            )?;
        }
        if !cfg.site.base_url.is_empty() {
            for (rel, xml) in sitemaps(
                &cfg.site.base_url,
                &renderer.i18n().locales,
                // Fallback pages are another language's content: not listed.
                rendered
                    .iter()
                    .filter(|r| !r.tags.iter().any(|t| t == crate::tags::FALLBACK_TAG))
                    .map(|r| r.path.as_str()),
            ) {
                write_published(&staging, &output, Path::new(&rel), xml.as_bytes())?;
            }
        }

        let manifest = serde_json::to_vec_pretty(&Manifest {
            engine: env!("CARGO_PKG_VERSION"),
            routes: &rendered,
        })?;
        crate::storage::admit(&staging, manifest.len() as u64)?;
        std::fs::write(staging.join(MANIFEST), manifest)?;
        Ok((rendered, static_files, failed))
    })();

    time("release preload", || drop(bulk));
    let (rendered, static_files, failed) = match result {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    if let Err(e) = time("swap into place", || swap_into_place(&staging, &output)) {
        // A refused swap (the floor, a foreign folder) leaves the published
        // generation; the finished build must not keep holding the disk.
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    // Pages that failed kept their last good copy and the rest went out
    // (DECISIONS.md, "Compartments: the core"); the build still fails, so
    // a deploy or CI sees it.
    if !failed.is_empty() {
        anyhow::bail!(
            "{} page(s) failed to render; the other pages were written and each failed page \
             keeps its last good copy, if it had one:\n  {}",
            failed.len(),
            failed.join("\n  ")
        );
    }

    Ok(BuildReport {
        output,
        routes: rendered,
        static_files,
        warnings,
        elapsed: started.elapsed(),
    })
}

/// Render `routes` into `staging` on `jobs` threads and return them in
/// route order (the manifest and sitemap stay deterministic), with the
/// pages that failed.
///
/// Workers take the next route from a shared counter, so slow pages do not
/// hold up a fixed share. Each render is independent: templates are shared
/// read-only, cache tags are collected per thread, and data-backed template
/// functions block on the runtime handle they hold (never on the worker's
/// own runtime: these are plain threads).
///
/// A page whose template fails (an error or a panic) ends alone: its last
/// good copy in `previous` is kept, with the tags it had, and the others
/// carry on (DECISIONS.md, "Compartments: the core"). Failing to write a
/// file is not a page's fault and stops the build.
///
/// On hosts that boot with `isolcpus`, the kernel never moves threads
/// between isolated CPUs, so every worker would share the CPU the process
/// started on. `ENGINE_BUILD_PIN_CPUS=1` pins worker *n* to the *n*-th CPU
/// the process may use (Linux only); elsewhere it is not needed.
fn render_parallel(
    renderer: &Renderer,
    routes: &[&Route],
    staging: &Path,
    previous: &Path,
    jobs: usize,
) -> Result<(Vec<RenderedRoute>, Vec<String>)> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // `[cache.cdn]`: each page's surrogate keys beside it, for the front
    // door (crate::cdn).
    let cdn = &renderer.config().cache.cdn;
    let shared_cc = cdn.enabled.then(|| cdn.shared_cache_control());
    let old_tags = std::sync::OnceLock::new();
    let write_one = |route: &Route, html: &[u8], tags: Vec<String>| -> Result<RenderedRoute> {
        write_published(staging, previous, &route.output, html)?;
        if let Some(cc) = &shared_cc {
            let keys = crate::cdn::KeyHeaders::new(&cdn.page_keys(&tags), cc.clone());
            crate::cdn::write_marker(staging, &route.output, &keys)
                .with_context(|| format!("writing the surrogate keys of {}", route.path))?;
        }
        Ok(RenderedRoute {
            path: route.path.clone(),
            output: route.output.clone(),
            template: route.template.clone(),
            mode: route.mode,
            tags,
            sha256: sha256_hex(html),
        })
    };
    // The page, and why it failed if it did (its last good copy kept when
    // there is one).
    let render_one = |route: &Route| -> Result<PageResult> {
        let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            renderer.render_for_publish(route)
        }));
        let failure = match rendered {
            Ok(Ok((html, tags, cards))) => {
                let tags: Vec<String> = tags.into_iter().map(|t| t.to_string()).collect();
                let page = write_one(route, html.as_bytes(), tags)?;
                for card in &cards {
                    build_card(staging, previous, card);
                }
                return Ok((Some(page), None));
            }
            Ok(Err(e)) => format!("{}: {e:#}", route.path),
            Err(p) => format!(
                "{}: the render panicked: {}",
                route.path,
                crate::compartments::panic_message(&*p)
            ),
        };
        let old = previous.join(&route.output);
        let Ok(body) = std::fs::read(&old) else {
            return Ok((None, Some(format!("{failure} (no earlier copy)"))));
        };
        let tags = old_tags
            .get_or_init(|| previous_tags(previous))
            .get(&route.path)
            .cloned()
            .unwrap_or_default();
        let kept = write_one(route, &body, tags)?;
        // Its card too, if it had one.
        if let Some((_, rel)) = crate::cards::location(&route.path) {
            let _ = copy_previous(staging, previous, &rel);
        }
        Ok((
            Some(kept),
            Some(format!("{failure} (its last good copy is kept)")),
        ))
    };
    let jobs = jobs.min(routes.len()).max(1);
    let results: Vec<(usize, Result<PageResult>)> = if jobs == 1 {
        let mut out = Vec::new();
        for (i, r) in routes.iter().enumerate() {
            let x = render_one(r);
            let stop = x.is_err();
            out.push((i, x));
            if stop {
                break;
            }
        }
        out
    } else {
        let pin = std::env::var(PIN_ENV).is_ok_and(|v| v.trim() == "1");
        let cpus = if pin {
            affinity::allowed_cpus()
        } else {
            Vec::new()
        };
        let next = AtomicUsize::new(0);
        let failed = AtomicBool::new(false);
        let mut results: Vec<(usize, Result<PageResult>)> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..jobs)
                .map(|w| {
                    let (next, failed, render_one, cpus) = (&next, &failed, &render_one, &cpus);
                    std::thread::Builder::new()
                        .name(format!("engine-build-{w}"))
                        .spawn_scoped(scope, move || {
                            if let Some(cpu) = cpus.get(w % cpus.len().max(1)) {
                                affinity::pin_current_thread(*cpu);
                            }
                            let mut out = Vec::new();
                            // Only a write error stops the others.
                            while !failed.load(Ordering::Relaxed) {
                                let i = next.fetch_add(1, Ordering::Relaxed);
                                let Some(route) = routes.get(i) else { break };
                                let r = render_one(route);
                                if r.is_err() {
                                    failed.store(true, Ordering::Relaxed);
                                }
                                out.push((i, r));
                            }
                            out
                        })
                        .expect("spawning a build thread")
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|h| h.join().expect("a build thread panicked"))
                .collect()
        });
        results.sort_by_key(|(i, _)| *i);
        results
    };
    let mut done = Vec::with_capacity(results.len());
    let mut failed = Vec::new();
    for (_, r) in results {
        let (page, why) = r?;
        done.extend(page);
        failed.extend(why);
    }
    Ok((done, failed))
}

/// One page of a build: what was written (if anything) and why it failed
/// (if it did).
type PageResult = (Option<RenderedRoute>, Option<String>);

/// The cache tags each page had in the previous build's manifest.
fn previous_tags(output: &Path) -> std::collections::HashMap<String, Vec<String>> {
    let Ok(text) = std::fs::read(output.join(MANIFEST)) else {
        return Default::default();
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&text) else {
        return Default::default();
    };
    v["routes"]
        .as_array()
        .map(|routes| {
            routes
                .iter()
                .filter_map(|r| {
                    let path = r["path"].as_str()?.to_string();
                    let tags = r["tags"]
                        .as_array()?
                        .iter()
                        .filter_map(|t| t.as_str().map(str::to_string))
                        .collect();
                    Some((path, tags))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// CPU pinning for build threads (see [`render_parallel`]).
#[cfg(target_os = "linux")]
mod affinity {
    /// The CPUs this process may run on, in order.
    pub fn allowed_cpus() -> Vec<usize> {
        // SAFETY: `set` is a plain bitmask owned by this frame; the kernel
        // writes at most `size_of::<cpu_set_t>()` bytes into it.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) != 0 {
                return Vec::new();
            }
            (0..libc::CPU_SETSIZE as usize)
                .filter(|&c| libc::CPU_ISSET(c, &set))
                .collect()
        }
    }

    /// Pin the calling thread to `cpu` (best effort).
    pub fn pin_current_thread(cpu: usize) {
        // SAFETY: as above; pid 0 is the calling thread.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(cpu, &mut set);
            let _ = libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod affinity {
    pub fn allowed_cpus() -> Vec<usize> {
        Vec::new()
    }
    pub fn pin_current_thread(_: usize) {}
}

struct Globals {
    site: Value,
    ui: Value,
    engine: Value,
    locales: Arc<crate::i18n::Locales>,
}

impl Globals {
    fn new(
        cfg: &SiteConfig,
        ui: &UiProviders,
        assets: &crate::assets::StaticAssets,
        locales: &crate::i18n::Locales,
    ) -> Self {
        // A provider given as a site path (`/css/site.css`) of a `static/`
        // file gets the file's hashed URL, like `asset()`.
        let href = |p: &crate::ui::Provider| -> Option<String> {
            let h = p.href()?;
            Some(match p {
                crate::ui::Provider::Url(u) if u.starts_with('/') => {
                    assets.url(u).unwrap_or_else(|_| h.to_string())
                }
                _ => h.to_string(),
            })
        };
        Globals {
            site: context! {
                name => cfg.site.name,
                base_url => cfg.site.base_url,
                description => cfg.site.description,
                author => cfg.site.author,
                language => locales.default().tag.as_ref(),
                dir => locales.default().dir(),
                locales => locales
                    .list()
                    .iter()
                    .map(|l| context! {
                        tag => l.tag.as_ref(),
                        name => l.name,
                        dir => l.dir(),
                        url => locales.path(l, "/"),
                    })
                    .collect::<Vec<_>>(),
                nav => cfg.site.nav,
                extra => cfg.site.extra,
            },
            ui: context! {
                css => href(&ui.css),
                js => href(&ui.behaviour),
                theme => ui.theme_href,
            },
            engine: context! {
                version => env!("CARGO_PKG_VERSION"),
                preset => crate::features::PRESET,
            },
            locales: Arc::new(locales.clone()),
        }
    }
}

fn template_error(e: minijinja::Error) -> anyhow::Error {
    // Keeps the cause (a database that is unavailable answers 503).
    crate::templates::render_error(e)
}

fn render_route(
    env: &minijinja::Environment<'static>,
    g: &Globals,
    content: &Content,
    cfg: &SiteConfig,
    route: &Route,
    extra: Option<&Value>,
) -> Result<(String, Vec<CacheTag>)> {
    let (result, tags) = tags::collect(|| -> Result<String> {
        // Every page reads site settings and navigation.
        tags::record(CacheTag::singleton("site"));
        let route_locale = route.locale.as_ref().map(|p| p.tag.as_ref());
        let home_crumb = || {
            content
                .section_index_in("", route_locale)
                .map(|h| vec![context! { title => h.title, url => h.url }])
                .unwrap_or_default()
        };

        let (page, breadcrumbs) = match &route.source {
            RouteSource::Content(i) => {
                let p = &content.pages[*i];
                tags::record(p.tag());
                let mut v = page_value(p);
                if let Some(t) = &route.title {
                    v = merge(v, context! { title => t });
                }
                if let Some(d) = &route.description {
                    v = merge(v, context! { description => d });
                }
                let crumbs: Vec<Value> = content
                    .ancestors(p)
                    .into_iter()
                    .map(|a| context! { title => a.title, url => a.url })
                    .collect();
                (v, crumbs)
            }
            RouteSource::Explicit(_) => (
                context! {
                    title => route.title.clone().unwrap_or_default(),
                    description => route.description,
                    url => route.path,
                },
                home_crumb(),
            ),
            RouteSource::Dynamic {
                route: i,
                page,
                tags,
                ..
            } => {
                for t in tags {
                    tags::record(t.clone());
                }
                let mut v = page.clone();
                v = merge(v, context! { url => route.path });
                if let Some(t) = &route.title {
                    v = merge(v, context! { title => t });
                }
                // Breadcrumbs: home, then the route's own listing page if
                // the site has one (`/articles/` for `/articles/{slug}/`).
                let mut crumbs = home_crumb();
                let parent =
                    routes::normalize_path(cfg.routes[*i].path.split('{').next().unwrap_or("/"));
                if parent != "/"
                    && let Some(r) = cfg
                        .routes
                        .iter()
                        .find(|r| !r.is_pattern() && routes::normalize_path(&r.path) == parent)
                {
                    crumbs.push(context! {
                        title => r.title.clone().unwrap_or_else(|| parent.clone()),
                        url => parent,
                    });
                } else if let Some(p) = content.by_url(&parent).filter(|_| parent != "/") {
                    crumbs.push(context! { title => p.title, url => p.url });
                }
                (v, crumbs)
            }
        };
        let listing = route.listing.as_ref().map(|l| {
            tags::record(CacheTag::collection(
                l.section
                    .split('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("page"),
            ));
            let locale = route.locale.as_ref().map(|p| p.tag.as_ref());
            let all = content.section_pages_in(&l.section, locale);
            let base = content
                .section_index_in(&l.section, locale)
                .map(|s| s.url.clone())
                .unwrap_or_else(|| "/".into());
            let items: Vec<Value> = if l.per_page == 0 {
                all.iter().map(|p| page_value(p)).collect()
            } else {
                all.iter()
                    .skip((l.number - 1) * l.per_page)
                    .take(l.per_page)
                    .map(|p| page_value(p))
                    .collect()
            };
            let urls: Vec<Value> = (1..=l.total)
                .map(|n| {
                    context! {
                        number => n,
                        url => routes::page_url(&base, n),
                        current => n == l.number,
                    }
                })
                .collect();
            context! {
                pages => items,
                number => l.number,
                total => l.total,
                prev_url => (l.number > 1).then(|| routes::page_url(&base, l.number - 1)),
                next_url => (l.number < l.total).then(|| routes::page_url(&base, l.number + 1)),
                urls => urls,
            }
        });

        let listing = listing.or_else(|| match &route.source {
            RouteSource::Dynamic { listing, .. } => listing.clone(),
            _ => None,
        });
        let feed = match &route.source {
            RouteSource::Explicit(i) => cfg.routes.get(*i).and_then(|r| r.feed.as_ref()),
            _ => None,
        };
        let ctx = context! {
            site => g.site.clone(),
            ui => g.ui.clone(),
            engine => g.engine.clone(),
            page => page,
            breadcrumbs => breadcrumbs,
            listing => listing,
            feed => feed.map(Value::from_serialize),
            route => context! {
                path => route.path,
                mode => route.mode.as_str(),
                template => route.template,
            },
        };
        // A multilingual site's page: its language, direction and versions.
        let ctx = match &route.locale {
            Some(pl) => {
                let locales = g.locales.as_ref();
                let l = locales.get(&pl.tag);
                let translations: Vec<Value> = pl
                    .versions
                    .iter()
                    .filter_map(|(tag, path)| {
                        let x = locales.get(tag)?;
                        Some(context! {
                            locale => tag.as_ref(),
                            name => x.name,
                            dir => x.dir(),
                            url => path,
                            current => *tag == pl.tag,
                        })
                    })
                    .collect();
                // A fallback page: the content's own language and
                // direction, for the layout to put on the content.
                let content = pl.content.as_deref();
                merge(
                    ctx,
                    context! {
                        locale => pl.tag.as_ref(),
                        lang => pl.tag.as_ref(),
                        dir => l.map_or("ltr", |l| l.dir()),
                        translations => translations,
                        fallback => content.is_some(),
                        content_lang => content,
                        content_dir => content.map(|c| if crate::i18n::data::is_rtl(c) { "rtl" } else { "ltr" }),
                    },
                )
            }
            None => ctx,
        };
        let ctx = match extra {
            Some(extra) => merge(ctx, extra.clone()),
            None => ctx,
        };
        env.get_template(&route.template)
            .and_then(|t| t.render(ctx))
            .map_err(template_error)
            .with_context(|| format!("rendering {} with {}", route.path, route.template))
    });
    Ok((crate::components::dedup_assets(result?), tags.into_vec()))
}

fn merge(base: Value, extra: Value) -> Value {
    let mut m: BTreeMap<String, Value> = BTreeMap::new();
    for v in [base, extra] {
        if let Ok(iter) = v.try_iter() {
            for k in iter {
                if let Ok(val) = v.get_item(&k) {
                    m.insert(k.to_string(), val);
                }
            }
        }
    }
    Value::from(m)
}

/// Copy the file `rel` of the previous output into `staging` (a hard link
/// when it can). `false` when there was none.
fn copy_previous(staging: &Path, previous: &Path, rel: &Path) -> bool {
    let old = previous.join(rel);
    if !old.is_file() {
        return false;
    }
    let new = staging.join(rel);
    if let Some(dir) = new.parent()
        && std::fs::create_dir_all(dir).is_err()
    {
        return false;
    }
    std::fs::hard_link(&old, &new).is_ok() || std::fs::copy(&old, &new).is_ok()
}

/// A page's social card in a build: the previous build's copy when it
/// shows the same (its hash), else drawn now. A card that fails keeps its
/// last good copy and is reported; it never fails the build (the
/// `sharing` compartment's rule).
fn build_card(staging: &Path, previous: &Path, card: &crate::cards::Request) {
    let old = previous.join(&card.rel);
    let same = std::fs::File::open(&old).ok().and_then(|mut f| {
        use std::io::Read;
        let mut head = vec![0u8; crate::cards::HEAD_BYTES];
        let n = f.read(&mut head).ok()?;
        crate::cards::hash_in(&head[..n])
    });
    if same.as_deref() == Some(card.hash.as_str()) && copy_previous(staging, previous, &card.rel) {
        return;
    }
    let drawn =
        crate::compartments::isolated(None, crate::compartments::Compartment::Sharing, || {
            crate::cards::draw(card)
        })
        .and_then(|png| write_new(staging, &card.rel, &png));
    if let Err(e) = drawn {
        let kept = copy_previous(staging, previous, &card.rel);
        eprintln!(
            "warning: social card {}: {e:#}{}",
            card.rel.display(),
            if kept {
                " (its last good copy is kept)"
            } else {
                ""
            }
        );
    }
}

/// `/` of a site whose every language has a prefix (see the build).
pub fn language_chooser(cfg: &SiteConfig, locales: &crate::i18n::Locales) -> String {
    let esc = |s: &str| {
        let mut o = String::new();
        crate::templates::escape_html(s, &mut o).expect("writing to a string");
        o
    };
    let home = |l: &crate::i18n::Locale| match &l.domain {
        Some(d) => format!("{d}/"),
        None => locales.path(l, "/"),
    };
    let d = locales.default();
    let mut links = String::new();
    let mut alts = String::new();
    for l in locales.list() {
        links.push_str(&format!(
            "<li><a href=\"{}\" hreflang=\"{}\" lang=\"{}\">{}</a></li>\n",
            esc(&home(l)),
            l.tag,
            l.tag,
            esc(&l.name)
        ));
        alts.push_str(&format!(
            "<link rel=\"alternate\" hreflang=\"{}\" href=\"{}\">\n",
            l.tag,
            esc(&locales.public_url(&cfg.site.base_url, &locales.path(l, "/")))
        ));
    }
    format!(
        "<!doctype html>\n<html lang=\"{tag}\" dir=\"{dir}\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <meta http-equiv=\"refresh\" content=\"0; url={to}\">\n<title>{name}</title>\n{alts}</head>\n\
         <body>\n<main>\n<h1>{name}</h1>\n<ul>\n{links}</ul>\n</main>\n</body>\n</html>\n",
        tag = d.tag,
        dir = d.dir(),
        to = esc(&home(d)),
        name = esc(&cfg.site.name),
    )
}

/// The sitemap files of a site whose pages are at `paths`: `sitemap.xml`
/// alone on a site with one language; on a multilingual site
/// `sitemap.xml` is an index of one `sitemap-<language>.xml` per language,
/// each listing that language's pages at their public addresses (on the
/// language's own domain when it has one).
pub fn sitemaps<'a>(
    base_url: &str,
    locales: &crate::i18n::Locales,
    paths: impl Iterator<Item = &'a str>,
) -> Vec<(String, String)> {
    if !locales.is_multilingual() {
        return vec![("sitemap.xml".into(), sitemap_xml(base_url, paths))];
    }
    let mut by_lang: BTreeMap<String, Vec<String>> = locales
        .list()
        .iter()
        .map(|l| (l.tag.to_string(), Vec::new()))
        .collect();
    for p in paths {
        if let (Some(l), _) = locales.split(p) {
            by_lang
                .entry(l.tag.to_string())
                .or_default()
                .push(locales.public_url(base_url, p));
        }
    }
    let mut out = Vec::new();
    let mut index = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for (tag, urls) in by_lang {
        let rel = format!("sitemap-{}.xml", tag.to_ascii_lowercase());
        index.push_str(&format!(
            "  <sitemap><loc>{}/{rel}</loc></sitemap>\n",
            base_url.trim_end_matches('/')
        ));
        out.push((rel, sitemap_xml("", urls.iter().map(String::as_str))));
    }
    index.push_str("</sitemapindex>\n");
    out.push(("sitemap.xml".into(), index));
    out
}

/// `sitemap.xml` for the pages at `paths` (only page paths, ending in
/// `/`, are listed; feeds and files are not pages), sorted, so the same
/// pages always give the same bytes. Written by `engine build` and again
/// by the publisher whenever a page appears or goes.
pub fn sitemap_xml<'a>(base_url: &str, paths: impl Iterator<Item = &'a str>) -> String {
    // Absolute addresses (a language's own domain) are kept as they are.
    let mut list: Vec<&str> = paths.filter(|p| p.ends_with('/')).collect();
    list.sort_unstable();
    list.dedup();
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for p in list {
        // Paths are restricted to URL-safe characters by routes::check_route_path
        // and content::slug_segment, so no XML escaping is needed beyond `&`.
        let base = if p.starts_with('/') {
            base_url.trim_end_matches('/')
        } else {
            ""
        };
        s.push_str(&format!(
            "  <url><loc>{base}{}</loc></url>\n",
            p.replace('&', "&amp;")
        ));
    }
    s.push_str("</urlset>\n");
    s
}

/// SHA-256 of `body`, in lower-case hex.
pub fn sha256_hex(body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(body))
}

fn staging_dir(output: &Path) -> Result<PathBuf> {
    let name = output
        .file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("output folder {} has no name", output.display()))?;
    Ok(output.with_file_name(format!(".{name}.staging")))
}

/// Write a published file under `staging` with its pre-compressed copies
/// ([`crate::precompress`]): copies first, then the file. When the previous
/// build in `previous` holds exactly these bytes with fresh copies, the
/// copies are hard-linked from it instead of compressed again (files are
/// only ever replaced by rename, never changed in place, so the shared
/// inode cannot change under the new build).
fn write_published(staging: &Path, previous: &Path, rel: &Path, body: &[u8]) -> Result<()> {
    use crate::precompress::{self, Encoding};
    let old = previous.join(rel);
    let same = std::fs::symlink_metadata(&old).ok().filter(|m| {
        m.file_type().is_file()
            && m.len() == body.len() as u64
            && std::fs::read(&old).ok().as_deref() == Some(body)
    });
    let precompresses = build_precompresses();
    if !precompresses {
        return match same {
            Some(_) => link_new(staging, rel, &old, body),
            None => write_new(staging, rel, body),
        };
    }
    let reused = (|| {
        if !precompress::compressible(rel) || body.len() < precompress::MIN_BYTES {
            // Nothing to compress: the unchanged file is linked alone.
            return same.is_some();
        }
        let Some(meta) = &same else {
            return false;
        };
        let fresh: Vec<Encoding> = Encoding::ALL
            .into_iter()
            .filter(|e| precompress::fresh(meta, &e.sidecar(&old)).is_some())
            .collect();
        if fresh.is_empty() {
            return false;
        }
        let dest = staging.join(rel);
        if let Some(parent) = dest.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return false;
        }
        fresh.iter().all(|e| {
            std::fs::hard_link(e.sidecar(&old), e.sidecar(&dest)).is_ok()
                || std::fs::copy(e.sidecar(&old), e.sidecar(&dest)).is_ok()
        })
    })();
    if reused {
        // The file itself too: an unchanged file costs no disk in a new
        // generation (files are replaced by rename, never changed in
        // place, so the shared inode stays this build's bytes).
        return link_new(staging, rel, &old, body);
    }
    for (e, copy) in precompress::encode_all(rel, body) {
        if let Some(c) = copy {
            write_new(staging, &e.sidecar(rel), &c)?;
        }
    }
    write_new(staging, rel, body)
}

/// Hard-link the previous generation's identical `old` as `rel` under
/// `root` (written anew where links are not possible), with the same
/// collision check as [`write_new`].
fn link_new(root: &Path, rel: &Path, old: &Path, body: &[u8]) -> Result<()> {
    let path = root.join(rel);
    if path.exists() {
        return write_new(root, rel, body);
    }
    // A link costs no file data, but its folder and entry are still new.
    crate::storage::admit(root, 1)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::hard_link(old, &path).is_ok() {
        return Ok(());
    }
    write_new(root, rel, body)
}

/// Write a file under `root`, refusing to overwrite (catches collisions
/// between `static/` files, engine assets and rendered pages).
fn write_new(root: &Path, rel: &Path, body: &[u8]) -> Result<()> {
    let path = root.join(rel);
    if path.exists() {
        bail!(
            "{} is produced twice (a file in static/ collides with a page or engine asset?)",
            rel.display()
        );
    }
    crate::storage::admit(root, body.len() as u64)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, body).with_context(|| format!("writing {}", path.display()))
}

/// Copy `static/` into the output, each file under its own name and under
/// its content-hashed name (a hard link to the same file and copies: no
/// extra disk), so `asset()` URLs and hand-written paths both work.
fn copy_static(src: &Path, dest: &Path, previous: &Path) -> Result<usize> {
    let mut n = 0;
    walk_static(src, |rel, body| {
        write_published(dest, previous, rel, body)?;
        link_hashed(dest, rel, &crate::assets::hashed_rel(rel, body))?;
        n += 1;
        Ok(())
    })?;
    Ok(n)
}

/// Give every file of `static/` (relative path, bytes) to `f`, one at a
/// time. Symlinks and dotfiles are skipped; reserved names are refused.
pub fn walk_static(src: &Path, mut f: impl FnMut(&Path, &[u8]) -> Result<()>) -> Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let ft = entry.file_type()?;
            let rel = entry.path().strip_prefix(src)?.to_path_buf();
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                if rel.starts_with("_engine") {
                    bail!("static/_engine/ is reserved for files the engine serves");
                }
                if crate::precompress::is_sidecar(&rel) {
                    bail!(
                        "static/{}: names ending in .br or .gz after a text file's extension \
                         are the engine's pre-compressed copies; rename the file",
                        rel.display()
                    );
                }
                let body = std::fs::read(entry.path())?;
                f(&rel, &body)?;
            }
        }
    }
    Ok(())
}

/// Link `hashed` to the already written `rel` (and its pre-compressed
/// copies) under `root`; copies where hard links are not possible.
fn link_hashed(root: &Path, rel: &Path, hashed: &Path) -> Result<()> {
    use crate::precompress::Encoding;
    let from = root.join(rel);
    let to = root.join(hashed);
    if to.exists() {
        bail!(
            "static/{} and the hashed name of static/{} collide; rename one",
            hashed.display(),
            rel.display()
        );
    }
    let link = |a: &Path, b: &Path| -> Result<()> {
        std::fs::hard_link(a, b)
            .or_else(|_| std::fs::copy(a, b).map(|_| ()))
            .with_context(|| format!("writing {}", b.display()))
    };
    // Copies first, then the file (the order `precompress` relies on).
    for e in Encoding::ALL {
        let side = e.sidecar(&from);
        if side.is_file() {
            link(&side, &e.sidecar(&to))?;
        }
    }
    link(&from, &to)
}

fn swap_into_place(staging: &Path, output: &Path) -> Result<()> {
    if output.exists() {
        let ours = output.join(MANIFEST).is_file();
        let empty = output.is_dir() && std::fs::read_dir(output)?.next().is_none();
        if !(ours || empty) {
            let _ = std::fs::remove_dir_all(staging);
            bail!(
                "refusing to replace {}: it exists and was not created by `engine build` \
                 (no {MANIFEST}); remove it or choose another output folder",
                output.display()
            );
        }
        if empty && !std::fs::symlink_metadata(output)?.is_symlink() {
            std::fs::remove_dir(output)
                .with_context(|| format!("removing empty {}", output.display()))?;
        }
    }
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::generations::swap_in(staging, output).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn asset_links_static_files_by_content_hash() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "site.toml",
            "[site]\nname = \"A\"\n\n[ui]\ncss = \"/css/site.css\"\n",
        );
        let css = format!(
            "body {{ color: rgb(1, 2, 3); }}\n{}",
            "/* long enough to be worth compressing */\n".repeat(20)
        );
        let css = css.as_str();
        write(d.path(), "static/css/site.css", css);
        write(d.path(), "static/img/logo.svg", "<svg/>");
        write(
            d.path(),
            "templates/home.html",
            "{% extends \"base.html\" %}{% block main %}<img src=\"{{ asset('/img/logo.svg') }}\">{% endblock %}",
        );
        write(d.path(), "content/_index.md", "# Hi\n");
        build_site(d.path(), &BuildOptions::default()).unwrap();
        let out = d.path().join("public");
        let home = std::fs::read_to_string(out.join("index.html")).unwrap();
        let css_url = crate::assets::hashed_name("/css/site.css", css.as_bytes());
        let svg_url = crate::assets::hashed_name("/img/logo.svg", b"<svg/>");
        // `[ui] css` given as a site path gets the hashed URL too.
        assert!(home.contains(&format!("href=\"{css_url}\"")), "{home}");
        assert!(home.contains(&format!("src=\"{svg_url}\"")), "{home}");
        // The twin is the same file (a hard link), with its own copies.
        let plain = out.join("css/site.css");
        let twin = out.join(css_url.trim_start_matches('/'));
        assert_eq!(std::fs::read(&twin).unwrap(), css.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ino = |p: &Path| std::fs::metadata(p).unwrap().ino();
            assert_eq!(ino(&plain), ino(&twin));
        }
        for e in crate::precompress::Encoding::ALL {
            let meta = std::fs::metadata(&twin).unwrap();
            assert!(crate::precompress::fresh(&meta, &e.sidecar(&twin)).is_some());
        }
        // A missing file is a build error that names it.
        write(
            d.path(),
            "templates/home.html",
            "{% extends \"base.html\" %}{% block main %}{{ asset('/img/nope.svg') }}{% endblock %}",
        );
        let e = format!(
            "{:#}",
            build_site(d.path(), &BuildOptions::default()).unwrap_err()
        );
        assert!(e.contains("static/img/nope.svg"), "{e}");
    }

    #[test]
    fn builds_a_minimal_site_with_builtin_templates() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "site.toml",
            "[site]\nname='Mini'\nbase_url='https://mini.example'\n",
        );
        write(
            d.path(),
            "content/_index.md",
            "# Hello\n\nWelcome <here>.\n",
        );
        write(
            d.path(),
            "content/about.md",
            "+++\ntitle='About'\n+++\nAbout us.\n",
        );
        write(d.path(), "static/robots.txt", "User-agent: *\n");
        let report = build_site(d.path(), &BuildOptions::default()).unwrap();
        let out = d.path().join("public");
        assert_eq!(report.output, out);
        let home = std::fs::read_to_string(out.join("index.html")).unwrap();
        assert!(home.contains("<html lang=\"en\" dir=\"ltr\">"), "{home}");
        let tagbrush = crate::ui::TAGBRUSH_CSS.path;
        assert!(home.contains(tagbrush), "{home}");
        assert!(home.contains(crate::ui::TAGACTION_JS.path));
        assert!(out.join("about/index.html").is_file());
        assert!(out.join("404.html").is_file());
        assert!(out.join("robots.txt").is_file());
        let tagbrush = tagbrush.trim_start_matches('/');
        assert!(out.join(tagbrush).is_file());
        assert!(out.join(MANIFEST).is_file());
        // Static files also get their content-hashed twin.
        let twin = crate::assets::hashed_rel(Path::new("robots.txt"), b"User-agent: *\n");
        assert!(out.join(&twin).is_file(), "{}", twin.display());
        let sitemap = std::fs::read_to_string(out.join("sitemap.xml")).unwrap();
        assert!(sitemap.contains("https://mini.example/about/"));
        let about = report.routes.iter().find(|r| r.path == "/about/").unwrap();
        assert_eq!(about.tags, ["i:page:about", "s:site"]);

        // Every text file big enough has its copies; small ones do not.
        for f in ["index.html", tagbrush] {
            for e in crate::precompress::Encoding::ALL {
                let side = e.sidecar(&out.join(f));
                let meta = std::fs::metadata(out.join(f)).unwrap();
                assert!(
                    crate::precompress::fresh(&meta, &side).is_some(),
                    "{} (fresh)",
                    side.display()
                );
            }
        }
        assert!(!out.join("robots.txt.br").exists(), "too small to gain");

        // Rebuild replaces our own output; unchanged files keep their
        // copies (linked from the previous build, not compressed again).
        #[cfg(unix)]
        let ino = |p: &Path| std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(p).unwrap());
        #[cfg(unix)]
        let before = ino(&out.join("index.html.br"));
        build_site(d.path(), &BuildOptions::default()).unwrap();
        #[cfg(unix)]
        assert_eq!(ino(&out.join("index.html.br")), before);
        // A changed page gets new copies.
        write(
            d.path(),
            "content/_index.md",
            &format!(
                "+++\ntitle='Home'\n+++\n{}\n",
                "Changed home page. ".repeat(60)
            ),
        );
        build_site(d.path(), &BuildOptions::default()).unwrap();
        let br = std::fs::read(out.join("index.html.br")).unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut brotli::Decompressor::new(&br[..], 4096), &mut text)
            .unwrap();
        assert_eq!(
            text,
            std::fs::read_to_string(out.join("index.html")).unwrap()
        );
        assert!(text.contains("Changed home page."));
    }

    #[test]
    fn refuses_to_replace_foreign_output() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "site.toml", "[site]\nname='x'\n");
        write(d.path(), "public/important.txt", "keep me");
        let err = build_site(d.path(), &BuildOptions::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains("refusing"), "{err}");
        assert!(d.path().join("public/important.txt").is_file());
        assert!(!d.path().join(".public.staging").exists());
    }

    #[test]
    fn a_multilingual_site_builds_each_language_with_hreflang_and_sitemaps() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "site.toml",
            "[site]\nname = 'Site'\nbase_url = 'https://example.com'\n\
             [i18n]\nlocales = ['en', 'pl', 'ar']\ntime_zone = 'Europe/Warsaw'\n\
             [i18n.domains]\nar = 'https://example.ae'\n\
             [[routes]]\npath = '/contact/'\ntemplate = 'contact.html'\n\
             [routes.paths]\npl = '/kontakt/'\n",
        );
        write(d.path(), "content/_index.md", "# Home\n");
        write(d.path(), "content/_index.pl.md", "# Strona główna\n");
        write(
            d.path(),
            "content/about.md",
            "+++\ntitle='About'\n+++\nAbout us.\n",
        );
        write(
            d.path(),
            "content/about.pl.md",
            "+++\ntitle='O nas'\nslug='o-nas'\n+++\nO nas.\n",
        );
        write(
            d.path(),
            "templates/contact.html",
            "{% extends \"base.html\" %}{% block main %}<p>{{ t('contact-title') }}|\
             {{ t('items', count=3) }}|{{ '2026-11-30T23:30:00Z' | format_date(style='long') }}|\
             {{ 1234.5 | format_currency('EUR') }}</p>{% endblock %}",
        );
        write(
            d.path(),
            "locales/en.ftl",
            "contact-title = Contact\nitems = { $count ->\n    [one] { $count } item\n   *[other] { $count } items\n}\n",
        );
        write(
            d.path(),
            "locales/pl.ftl",
            "contact-title = Kontakt\nitems = { $count ->\n    [one] { $count } rzecz\n    [few] { $count } rzeczy\n   *[many] { $count } rzeczy\n}\n",
        );
        build_site(d.path(), &BuildOptions::default()).unwrap();
        let out = d.path().join("public");
        let read = |p: &str| std::fs::read_to_string(out.join(p)).unwrap();
        let about_pl = read("pl/o-nas/index.html");
        assert!(
            about_pl.contains("<html lang=\"pl\" dir=\"ltr\">"),
            "{about_pl}"
        );
        assert!(about_pl.contains(
            "<link rel=\"alternate\" hreflang=\"en\" href=\"https://example.com/about/\">"
        ));
        assert!(about_pl.contains(
            "<link rel=\"alternate\" hreflang=\"x-default\" href=\"https://example.com/about/\">"
        ));
        // A page with no Arabic version names none.
        assert!(!about_pl.contains("hreflang=\"ar\""), "{about_pl}");
        assert!(!out.join("ar/about/index.html").exists());
        let contact_pl = read("pl/kontakt/index.html");
        assert!(
            contact_pl.contains("Kontakt|3 rzeczy|1 grudnia 2026|1234,50\u{a0}€"),
            "{contact_pl}"
        );
        let contact_en = read("contact/index.html");
        assert!(
            contact_en.contains("Contact|3 items|December 1, 2026|€1,234.50"),
            "{contact_en}"
        );
        let contact_ar = read("ar/contact/index.html");
        assert!(
            contact_ar.contains("<html lang=\"ar\" dir=\"rtl\">"),
            "{contact_ar}"
        );
        // Arabic has no site catalogue: English text, Arabic numbers.
        assert!(contact_ar.contains("Contact|٣ items"), "{contact_ar}");
        assert!(
            contact_ar.contains("<link rel=\"canonical\" href=\"https://example.ae/contact/\">")
        );
        assert!(contact_ar.contains("hreflang=\"pl\" href=\"https://example.com/pl/kontakt/\""));
        let index = read("sitemap.xml");
        assert!(
            index.contains("<loc>https://example.com/sitemap-pl.xml</loc>"),
            "{index}"
        );
        let ar = read("sitemap-ar.xml");
        assert!(
            ar.contains("<loc>https://example.ae/contact/</loc>"),
            "{ar}"
        );
        let pl = read("sitemap-pl.xml");
        assert!(
            pl.contains("<loc>https://example.com/pl/o-nas/</loc>"),
            "{pl}"
        );
        assert!(!pl.contains("/about/"), "{pl}");
    }

    #[test]
    fn failed_build_keeps_previous_output() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "site.toml", "[site]\nname='x'\n");
        write(d.path(), "content/a.md", "A");
        build_site(d.path(), &BuildOptions::default()).unwrap();
        write(
            d.path(),
            "content/b.md",
            "+++\ntemplate='missing.html'\n+++\n",
        );
        let err = format!(
            "{:#}",
            build_site(d.path(), &BuildOptions::default()).unwrap_err()
        );
        assert!(err.contains("missing.html"), "{err}");
        assert!(d.path().join("public/a/index.html").is_file());
    }

    #[test]
    fn a_page_that_fails_keeps_its_last_good_copy_and_the_rest_carries_on() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "site.toml", "[site]\nname='x'\n");
        write(d.path(), "content/a.md", "First A");
        write(
            d.path(),
            "content/b.md",
            "+++\ntemplate='b.html'\n+++\nFirst B",
        );
        write(d.path(), "templates/b.html", "<p>B: {{ page.content }}</p>");
        build_site(d.path(), &BuildOptions::default()).unwrap();
        let b = d.path().join("public/b/index.html");
        assert!(std::fs::read_to_string(&b).unwrap().contains("First B"));
        // b's template now fails at render time; a changed.
        write(
            d.path(),
            "templates/b.html",
            "<p>{{ no_such_function() }}</p>",
        );
        write(d.path(), "content/a.md", "Second A");
        let err = format!(
            "{:#}",
            build_site(d.path(), &BuildOptions::default()).unwrap_err()
        );
        assert!(err.contains("1 page(s) failed"), "{err}");
        assert!(err.contains("last good copy is kept"), "{err}");
        let a = std::fs::read_to_string(d.path().join("public/a/index.html")).unwrap();
        assert!(a.contains("Second A"), "the other pages went out: {a}");
        assert!(std::fs::read_to_string(&b).unwrap().contains("First B"));
        let manifest = std::fs::read_to_string(d.path().join("public").join(MANIFEST)).unwrap();
        assert!(manifest.contains("\"/b/\""), "{manifest}");
    }

    #[test]
    fn static_collisions_are_errors() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "site.toml", "[site]\nname='x'\n");
        write(d.path(), "content/a.md", "A");
        write(d.path(), "static/a/index.html", "clash");
        assert!(build_site(d.path(), &BuildOptions::default()).is_err());
    }
}
