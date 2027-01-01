//! Hammerwright's `admin` feature: a server-rendered admin under `/admin/`.
//!
//! * content of every type in `types/*.toml`: list (search, pagination),
//!   create, edit, delete, with forms generated from the type
//!   ([`forms`]); revision history with view and restore;
//! * taxonomy terms: rename, delete;
//! * accounts, and with `roles`, roles with per-type and per-field rights;
//! * your profile: password, two-factor sign-in.
//!
//! Every page is plain HTML forms that work without JavaScript; htmx
//! (bundled, served from `/_engine/ui/`) boosts links and forms and filters
//! lists as you type. Saves carry the version they edited: a save over
//! someone else's newer version is refused with a conflict screen that keeps
//! the editor's changes and shows the current version (optimistic locking,
//! see `engine_content::store`). Rights are checked on the server for every
//! request (see [`forms::parse`]).

#[cfg(feature = "api")]
mod apitokens;
#[cfg(feature = "oauth")]
mod apps;
mod archive;
mod audit;
mod blocksapi;
mod bundle_zip;
#[cfg(feature = "forms")]
mod consents;
mod content;
mod contrib;
pub mod design;
#[cfg(feature = "visual-editor")]
mod editor;
pub mod environments;
mod environments_web;
pub mod forms;
#[cfg(feature = "forms")]
mod formsadmin;
mod holds;
#[cfg(feature = "jobs")]
pub mod jobs;
#[cfg(feature = "jobs")]
pub mod maintenance;
#[cfg(feature = "media")]
mod media;
#[cfg(feature = "media")]
mod media_library;
#[cfg(feature = "forms")]
mod moderation;
#[cfg(feature = "payments")]
mod orders;
mod people;
#[cfg(any(feature = "workflow", feature = "visual-editor"))]
pub mod preview;
#[cfg(feature = "jobs")]
pub mod privacy;
#[cfg(feature = "workflow")]
pub mod privacy_part;
#[cfg(feature = "workflow")]
pub mod quality;
mod readings;
#[cfg(feature = "workflow")]
pub mod releases;
#[cfg(feature = "roles")]
mod rolechanges;
mod security;
pub mod sharing;
mod sharing_web;
mod translation_files;
mod translations;
#[cfg(feature = "jobs")]
mod webhooks;
#[cfg(feature = "workflow")]
pub mod workflow;
#[cfg(feature = "workflow")]
mod workflowdefs;

use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::{get, post};
use engine_auth::web::{
    FormData, Ui, UiAsset, Web, csrf_ok, forbidden_csrf, see_other, url_encode,
};
use engine_auth::{Action, Auth, Session};
use engine_content::{ContentSite, Store};
use include_dir::{Dir, include_dir};
use minijinja::{Value, context};
use serde::Serialize;

/// What a guard returns instead of going on: the page to send (a sign-in
/// redirect, a refusal). Boxed, because a `Response` is large and the
/// guards' successful path should not carry its size.
pub(crate) type Refusal = Box<Response>;

static TEMPLATES: Dir<'static> = include_dir!("$CARGO_MANIFEST_DIR/templates");

/// htmx, bundled (see `vendor/VENDOR.toml`).
pub const HTMX_VERSION: &str = "2.0.11";
pub const HTMX: UiAsset = UiAsset {
    name: "htmx-2.0.11.min.js",
    body: include_bytes!("../vendor/htmx/htmx.min.js"),
    content_type: "text/javascript; charset=utf-8",
};
const HTMX_LICENSE: UiAsset = UiAsset {
    name: "htmx-LICENSE.txt",
    body: include_bytes!("../vendor/htmx/LICENSE"),
    content_type: "text/plain; charset=utf-8",
};

/// Uploads that continue (`templates/admin/media.html`): the module is
/// loaded by the media page only.
const UPLOAD_JS: UiAsset = UiAsset {
    name: "upload-2.mjs",
    body: include_bytes!("../assets/upload.mjs"),
    content_type: "text/javascript; charset=utf-8",
};

/// One file's page (`templates/admin/media_item.html`): choosing the focal
/// point by tapping the picture. The style is the whole media library's.
const FOCAL_JS: UiAsset = UiAsset {
    name: "focal-1.mjs",
    body: include_bytes!("../assets/focal.mjs"),
    content_type: "text/javascript; charset=utf-8",
};
const MEDIA_CSS: UiAsset = UiAsset {
    name: "media-1.css",
    body: include_bytes!("../assets/media.css"),
    content_type: "text/css; charset=utf-8",
};

/// The readings page's style (`templates/admin/readings.html`, D032):
/// loaded by that page only.
const READINGS_CSS: UiAsset = UiAsset {
    name: "readings-1.css",
    body: include_bytes!("../assets/readings.css"),
    content_type: "text/css; charset=utf-8",
};

/// Items per admin list page.
pub const PER_PAGE: i64 = 25;

/// The engine UI with the admin's templates and htmx (and, with
/// `visual-editor`, the editor's bundle: `.mjs` assets are modules that
/// only the page that needs them loads).
pub fn ui(site_name: &str) -> Arc<Ui> {
    #[allow(unused_mut)]
    let mut assets = vec![
        HTMX,
        HTMX_LICENSE,
        UPLOAD_JS,
        FOCAL_JS,
        MEDIA_CSS,
        READINGS_CSS,
    ];
    #[allow(unused_mut)]
    let mut dirs: Vec<&'static Dir<'static>> = vec![&TEMPLATES];
    #[cfg(feature = "visual-editor")]
    {
        assets.extend_from_slice(&editor::ASSETS);
        dirs.push(&editor::TEMPLATES);
    }
    #[cfg(feature = "oauth")]
    dirs.push(&engine_api::oauth::TEMPLATES);
    Arc::new(Ui::new(site_name, &dirs, &assets))
}

/// Why [`Admin::gate`] refused a request.
/// The admin's answer while the database is unavailable and the session
/// cannot be read.
pub(crate) const UNAVAILABLE: &str = "The admin is not available right now: the site's database cannot be reached. Try again in a minute.\n";

pub(crate) enum Denied {
    SignedOut,
    /// The session could not be read: the database is unavailable.
    Unavailable,
    NoAdminAccess(Box<Session>),
    /// An administrator with fewer passkeys than `[auth] admin_passkeys`.
    PasskeysRequired,
    /// An administrator with the passkeys but no confirmed backup (D008):
    /// a passkey more or confirmed recovery codes.
    BackupRequired,
    /// An account that held the old all-powerful `admin` role chooses its
    /// role first (R14; `/admin/role-choice/`).
    RoleChoice,
}

/// What the admin needs. Cheap to clone.
#[derive(Clone)]
pub struct Admin {
    inner: Arc<Inner>,
}

struct Inner {
    web: Web,
    store: Store,
    site: ContentSite,
    #[cfg(feature = "forms")]
    forms: Option<engine_forms::Forms>,
    #[cfg(any(feature = "workflow", feature = "visual-editor"))]
    preview: Option<Arc<dyn preview::Preview>>,
    #[cfg(feature = "visual-editor")]
    frames: editor::Frames,
    #[cfg(feature = "media")]
    media: Option<engine_media::MediaStore>,
    #[cfg(feature = "jobs")]
    jobs: Option<engine_jobs::Jobs>,
    #[cfg(feature = "api")]
    api_tokens: Option<engine_api::TokenStore>,
    #[cfg(feature = "oauth")]
    oauth: Option<engine_api::oauth::OAuth>,
    #[cfg(feature = "payments")]
    orders: Option<engine_payments::OrderStore>,
    #[cfg(feature = "payments")]
    payments: Option<engine_payments::Slot>,
    design: Option<design::Design>,
    /// The site's output folder (the redirect file is written there).
    output: Option<std::path::PathBuf>,
    /// The site's folder (environment bundles write its build files).
    site_dir: Option<std::path::PathBuf>,
    /// Content shared with the sites of this organisation (D055).
    sharing: Option<sharing::Sharing>,
    /// The site's own readings, in process (`/admin/readings/`, D032).
    readings: Option<Arc<dyn engine_core::readings::Source>>,
    /// The site purges its CDN by tag (`[cache.cdn] purge`): the Site
    /// maintenance page offers it.
    #[cfg(feature = "jobs")]
    cdn_purge: bool,
}

/// The `workflow` feature's schema.
pub fn workflow_migrations() -> Vec<engine_db::Migration> {
    if !cfg!(feature = "workflow") {
        return Vec::new();
    }
    let mut all = engine_db::refs::migrations();
    all.extend([
        engine_db::Migration::new(
            "workflow/0001_workflow",
            include_str!("../migrations/postgres/workflow_0001_workflow.sql"),
        )
        .with_account_refs(),
        engine_db::Migration::new(
            "workflow/0002_steps",
            include_str!("../migrations/postgres/workflow_0002_steps.sql"),
        )
        .with_account_refs(),
        engine_db::Migration::new(
            "workflow/0003_releases",
            include_str!("../migrations/postgres/workflow_0003_releases.sql"),
        )
        .with_account_refs(),
        engine_db::Migration::new(
            "workflow/0004_rollback",
            include_str!("../migrations/postgres/workflow_0004_rollback.sql"),
        )
        .with_account_refs(),
        engine_db::Migration::new(
            "workflow/0005_quality",
            include_str!("../migrations/postgres/workflow_0005_quality.sql"),
        ),
        engine_db::Migration::new(
            "workflow/0006_staged",
            include_str!("../migrations/postgres/workflow_0006_staged.sql"),
        ),
        engine_db::Migration::new(
            "workflow/0007_version",
            include_str!("../migrations/postgres/workflow_0007_version.sql"),
        ),
        engine_db::Migration::new(
            "workflow/0008_user_refs",
            include_str!("../migrations/postgres/workflow_0008_user_refs.sql"),
        ),
    ]);
    all
}

impl Admin {
    /// `web.ui` must come from [`ui`].
    pub fn new(web: Web, store: Store, site: ContentSite) -> Self {
        Admin {
            inner: Arc::new(Inner {
                web,
                store,
                site,
                #[cfg(feature = "forms")]
                forms: None,
                #[cfg(any(feature = "workflow", feature = "visual-editor"))]
                preview: None,
                #[cfg(feature = "visual-editor")]
                frames: editor::Frames::default(),
                #[cfg(feature = "media")]
                media: None,
                #[cfg(feature = "jobs")]
                jobs: None,
                #[cfg(feature = "api")]
                api_tokens: None,
                #[cfg(feature = "oauth")]
                oauth: None,
                #[cfg(feature = "payments")]
                orders: None,
                #[cfg(feature = "payments")]
                payments: None,
                design: None,
                output: None,
                site_dir: None,
                sharing: None,
                readings: None,
                #[cfg(feature = "jobs")]
                cdn_purge: false,
            }),
        }
    }

    /// The site's output folder, where the redirects manager writes the
    /// redirect file as soon as a redirect changes.
    pub fn with_output(mut self, dir: std::path::PathBuf) -> Self {
        self.inner_mut().output = Some(dir);
        self
    }

    /// Content shared with the other sites of the organisation
    /// (`/admin/sharing/`).
    pub fn with_sharing(mut self, s: sharing::Sharing) -> Self {
        self.inner_mut().sharing = Some(s);
        self
    }

    pub(crate) fn sharing(&self) -> Option<&sharing::Sharing> {
        self.inner.sharing.as_ref()
    }

    /// The site's folder: environment bundles (`/admin/environments/`)
    /// read and write its build files there.
    pub fn with_site_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.inner_mut().site_dir = Some(dir);
        self
    }

    pub(crate) fn site_dir(&self) -> Option<&std::path::Path> {
        self.inner.site_dir.as_deref()
    }

    /// Show the site's own readings, read-only, at `/admin/readings/`
    /// (D032). Levers stay in the control-room capsule.
    pub fn with_readings(mut self, src: Arc<dyn engine_core::readings::Source>) -> Self {
        self.inner_mut().readings = Some(src);
        self
    }

    pub(crate) fn readings(&self) -> Option<&dyn engine_core::readings::Source> {
        self.inner.readings.as_deref()
    }

    pub(crate) fn output(&self) -> Option<&std::path::Path> {
        self.inner.output.as_deref()
    }

    /// The server runs the Site maintenance page's purge by tag (it has the
    /// site's CDN purger, D039).
    #[cfg(feature = "jobs")]
    pub fn with_cdn_purge(mut self) -> Self {
        self.inner_mut().cdn_purge = true;
        self
    }

    #[cfg(feature = "jobs")]
    pub(crate) fn cdn_purge(&self) -> bool {
        self.inner.cdn_purge
    }

    fn inner_mut(&mut self) -> &mut Inner {
        Arc::get_mut(&mut self.inner).expect("configure the admin before cloning it")
    }

    /// Serve the component catalogue and design tokens at
    /// `/admin/api/components` and `/admin/api/tokens`.
    pub fn with_design(mut self, d: design::Design) -> Self {
        self.inner_mut().design = Some(d);
        self
    }

    pub(crate) fn design(&self) -> Option<&design::Design> {
        self.inner.design.as_ref()
    }

    /// Add the forms and submissions screens.
    #[cfg(feature = "forms")]
    pub fn with_forms(mut self, forms: engine_forms::Forms) -> Self {
        self.inner_mut().forms = Some(forms);
        self
    }

    /// How drafts are previewed in the site's templates.
    #[cfg(any(feature = "workflow", feature = "visual-editor"))]
    pub fn with_preview(mut self, p: Arc<dyn preview::Preview>) -> Self {
        self.inner_mut().preview = Some(p);
        self
    }

    /// Add the media library.
    #[cfg(feature = "media")]
    pub fn with_media(mut self, media: engine_media::MediaStore) -> Self {
        self.inner_mut().media = Some(media);
        self
    }

    #[cfg(feature = "media")]
    pub(crate) fn media(&self) -> Option<&engine_media::MediaStore> {
        self.inner.media.as_ref()
    }

    /// Add the jobs screen (Postgres sites only: the queue lives there).
    #[cfg(feature = "jobs")]
    pub fn with_jobs(mut self, jobs: engine_jobs::Jobs) -> Self {
        self.inner_mut().jobs = Some(jobs);
        self
    }

    #[cfg(feature = "jobs")]
    pub(crate) fn jobs(&self) -> Option<&engine_jobs::Jobs> {
        self.inner.jobs.as_ref()
    }

    /// Add the orders and donations screens (`payments`); refunds go
    /// through the running shop in `running` once it has started.
    #[cfg(feature = "payments")]
    pub fn with_orders(
        mut self,
        orders: engine_payments::OrderStore,
        running: engine_payments::Slot,
    ) -> Self {
        self.inner_mut().orders = Some(orders);
        self.inner_mut().payments = Some(running);
        self
    }

    /// The running shop (`None` until its compartment has started).
    #[cfg(feature = "payments")]
    pub(crate) fn payments(&self) -> Option<&engine_payments::Payments> {
        self.inner.payments.as_ref().and_then(|s| s.get())
    }

    #[cfg(feature = "payments")]
    pub(crate) fn orders(&self) -> Option<&engine_payments::OrderStore> {
        self.inner.orders.as_ref()
    }

    fn has_orders(&self) -> bool {
        #[cfg(feature = "payments")]
        {
            self.inner.orders.is_some()
        }
        #[cfg(not(feature = "payments"))]
        {
            false
        }
    }

    /// Add the API token screens.
    #[cfg(feature = "api")]
    pub fn with_api_tokens(mut self, t: engine_api::TokenStore) -> Self {
        self.inner_mut().api_tokens = Some(t);
        self
    }

    #[cfg(feature = "api")]
    pub(crate) fn api_tokens(&self) -> Option<&engine_api::TokenStore> {
        self.inner.api_tokens.as_ref()
    }

    /// Add the pages about apps.
    #[cfg(feature = "oauth")]
    pub fn with_oauth(mut self, o: engine_api::oauth::OAuth) -> Self {
        self.inner_mut().oauth = Some(o);
        self
    }

    #[cfg(feature = "oauth")]
    pub(crate) fn oauth(&self) -> Option<&engine_api::oauth::OAuth> {
        self.inner.oauth.as_ref()
    }

    #[cfg(feature = "forms")]
    pub(crate) fn forms(&self) -> Option<&engine_forms::Forms> {
        self.inner.forms.as_ref()
    }

    #[cfg(any(feature = "workflow", feature = "visual-editor"))]
    pub(crate) fn preview(&self) -> Option<&Arc<dyn preview::Preview>> {
        self.inner.preview.as_ref()
    }

    #[cfg(feature = "visual-editor")]
    pub(crate) fn frames(&self) -> &editor::Frames {
        &self.inner.frames
    }

    pub(crate) fn auth(&self) -> &Auth {
        &self.inner.web.auth
    }
    pub(crate) fn ui(&self) -> &Ui {
        &self.inner.web.ui
    }
    pub(crate) fn store(&self) -> &Store {
        &self.inner.store
    }
    pub(crate) fn site(&self) -> &ContentSite {
        &self.inner.site
    }

    /// The signed-in session allowed into the admin, or the response to
    /// send instead (sign-in redirect, 403, two-factor enrolment).
    pub(crate) async fn require(&self, headers: &HeaderMap, uri: &Uri) -> Result<Session, Refusal> {
        match self.gate(headers, uri.path()).await {
            Ok(s) => Ok(s),
            Err(Denied::SignedOut) => {
                let next = uri
                    .path_and_query()
                    .map(|p| p.as_str())
                    .unwrap_or("/admin/");
                Err(Box::new(see_other(&format!(
                    "/account/login/?next={}",
                    url_encode(next)
                ))))
            }
            Err(Denied::NoAdminAccess(s)) => Err(Box::new(self.message(
                &s,
                StatusCode::FORBIDDEN,
                "No access",
                "Your account has no rights in the admin. Ask an administrator for a role.",
            ))),
            Err(Denied::PasskeysRequired) => Err(Box::new(see_other("/account/passkeys/"))),
            Err(Denied::BackupRequired) => {
                let next = uri
                    .path_and_query()
                    .map(|p| p.as_str())
                    .unwrap_or("/admin/");
                Err(Box::new(see_other(&format!(
                    "/account/backup/?next={}",
                    url_encode(next)
                ))))
            }
            Err(Denied::RoleChoice) => Err(Box::new(see_other("/admin/role-choice/"))),
            Err(Denied::Unavailable) => Err(Box::new(engine_core::serve::unavailable(UNAVAILABLE))),
        }
    }

    /// The one admin gate, shared by the HTML admin and its JSON endpoints:
    /// a session, admin access (`can_use_admin`), and an administrator with the passkeys `[auth] admin_passkeys`
    /// asks for (they add them under `/account/passkeys/`) and a confirmed
    /// backup (D008, the step at `/account/backup/`).
    /// Per-type and per-field rights are checked by each handler on top.
    pub(crate) async fn gate(&self, headers: &HeaderMap, path: &str) -> Result<Session, Denied> {
        let s = match self.auth().try_signed_in(headers).await {
            Ok(Some(s)) => s,
            Ok(None) => return Err(Denied::SignedOut),
            Err(e) if engine_db::health::is_unavailable_any(&e) => {
                eprintln!("admin: reading session: {e:#}");
                return Err(Denied::Unavailable);
            }
            Err(e) => {
                eprintln!("admin: reading session: {e:#}");
                return Err(Denied::SignedOut);
            }
        };
        if !s.access.can_use_admin() {
            return Err(Denied::NoAdminAccess(Box::new(s)));
        }
        // Every privileged role (developers too) needs the passkey rule;
        // the backup step is for administrators (D008, D012).
        if s.user.passkeys < self.auth().passkeys_required(s.access.is_privileged()) {
            return Err(Denied::PasskeysRequired);
        }
        if !self.auth().backup_confirmed(&s.user, s.access.is_admin()) {
            return Err(Denied::BackupRequired);
        }
        if s.access.role_choice_due && path != "/admin/role-choice/" {
            return Err(Denied::RoleChoice);
        }
        Ok(s)
    }

    /// [`Self::require`] plus the CSRF check for a POST.
    pub(crate) async fn require_post(
        &self,
        headers: &HeaderMap,
        uri: &Uri,
        form: &FormData,
    ) -> Result<Session, Refusal> {
        let s = self.require(headers, uri).await?;
        if !csrf_ok(&s, headers, form) {
            return Err(Box::new(forbidden_csrf(self.ui())));
        }
        Ok(s)
    }

    /// Base context of every admin page.
    pub(crate) fn base(&self, s: &Session, title: &str) -> Value {
        let a = &s.access;
        let reg = self.store().registry();
        let types: Vec<Value> = reg
            .types()
            .filter(|t| a.can_some(&t.name, Action::View))
            .map(|t| context! { name => t.name, label => t.label })
            .collect();
        context! {
            title => title,
            // A message from the action before (engine_core::flash).
            flash => engine_core::flash::take(),
            user => context! { name => s.user.display_name(), email => s.user.email, roles => s.access.roles },
            csrf => s.csrf,
            nav => context! {
                types => types,
                taxonomy => a.can_manage_taxonomy() && reg.vocabularies().next().is_some(),
                users => a.can_manage_users(),
                roles => a.can_manage_users() && cfg!(feature = "roles"),
                security => a.is_admin(),
                forms => self.has_forms() && a.can_edit_forms(),
                moderation => self.has_forms() && a.can_manage_forms(),
                consents => self.has_forms() && a.can_manage_forms(),
                review => cfg!(feature = "workflow"),
                workflows => cfg!(feature = "workflow") && a.is_admin(),
                // Content roles only (D039): those who may view a whole
                // translatable type, on a site with more than one language.
                translations => reg.locales().is_multilingual()
                    && reg.types().any(|t| t.translatable && a.role_can(&t.name, Action::View)),
                releases => cfg!(feature = "workflow")
                    && (a.is_admin() || reg.types().any(|t| a.role_can(&t.name, Action::Edit))),
                media => self.has_media() && a.can_manage_media(),
                jobs => self.has_jobs() && a.can_operate(),
                webhooks => self.has_jobs() && a.can_operate(),
                audit => a.is_admin(),
                privacy => a.is_admin() && self.has_jobs(),
                readings => self.readings().is_some() && readings::may_see(a),
                maintenance => self.has_jobs() && a.is_admin(),
                environments => environments_web::may_use(self, a),
                sharing => sharing_web::may_use(self, a),
                redirects => a.can_operate(),
                role_requests => a.is_admin() && cfg!(feature = "roles"),
                models => a.can_develop() && !engine_content::lifecycle::of(self.store().db()).models().is_empty(),
                orders => self.has_orders() && a.is_admin(),
                api => self.has_api(),
                apps => self.has_oauth() && a.is_admin(),
            },
        }
    }

    fn has_media(&self) -> bool {
        #[cfg(feature = "media")]
        {
            self.inner.media.is_some()
        }
        #[cfg(not(feature = "media"))]
        {
            false
        }
    }

    fn has_api(&self) -> bool {
        #[cfg(feature = "api")]
        {
            self.inner.api_tokens.is_some()
        }
        #[cfg(not(feature = "api"))]
        {
            false
        }
    }

    fn has_oauth(&self) -> bool {
        #[cfg(feature = "oauth")]
        {
            self.inner.oauth.is_some()
        }
        #[cfg(not(feature = "oauth"))]
        {
            false
        }
    }

    fn has_jobs(&self) -> bool {
        #[cfg(feature = "jobs")]
        {
            self.inner.jobs.is_some()
        }
        #[cfg(not(feature = "jobs"))]
        {
            false
        }
    }

    fn has_forms(&self) -> bool {
        #[cfg(feature = "forms")]
        {
            self.inner.forms.is_some()
        }
        #[cfg(not(feature = "forms"))]
        {
            false
        }
    }

    pub(crate) fn page(&self, status: StatusCode, name: &str, base: Value, ctx: Value) -> Response {
        self.ui().page(status, name, merge(base, ctx))
    }

    pub(crate) fn message(
        &self,
        s: &Session,
        status: StatusCode,
        title: &str,
        message: &str,
    ) -> Response {
        self.page(
            status,
            "admin/message.html",
            self.base(s, title),
            context! { message },
        )
    }

    /// `503` while the database is unavailable (the admin page itself
    /// needs no database).
    pub(crate) fn unavailable(&self, s: &Session) -> Response {
        // `Retry-After` is added by the UI for every 503.
        self.message(
            s,
            StatusCode::SERVICE_UNAVAILABLE,
            "Not available right now",
            "The site's database cannot be reached at the moment. Nothing was changed. Try again in a minute.",
        )
    }

    pub(crate) fn not_found(&self, s: &Session) -> Response {
        self.message(
            s,
            StatusCode::NOT_FOUND,
            "Not found",
            "There is nothing here. It may have been deleted.",
        )
    }

    pub(crate) fn forbidden(&self, s: &Session, what: &str) -> Response {
        self.message(
            s,
            StatusCode::FORBIDDEN,
            "Not allowed",
            &format!("Your roles do not allow you to {what}."),
        )
    }

    /// A failure: `503` with `Retry-After` if its cause is that the database
    /// is unavailable (by the error's chain), else `500`.
    pub(crate) fn error(&self, s: &Session, e: impl Into<anyhow::Error>) -> Response {
        let e = e.into();
        eprintln!("admin: {e:#}");
        if engine_db::health::accounts_moving(&e) {
            return engine_core::serve::unavailable(engine_core::serve::ACCOUNTS_MOVING);
        }
        if engine_db::health::is_unavailable_any(&e) {
            return self.unavailable(s);
        }
        if engine_core::storage::is_full(&e) {
            return self.message(
                s,
                StatusCode::INSUFFICIENT_STORAGE,
                "Out of storage space",
                "The server is out of storage space for new data, so nothing was saved. Pages can \
                 still be read, and deleting still works. The hosting admin can make room \
                 (engine doctor shows how much is missing).",
            );
        }
        self.message(
            s,
            StatusCode::INTERNAL_SERVER_ERROR,
            "Something went wrong",
            "The server could not finish this request. Nothing was changed if the page did not say so.",
        )
    }

    /// A redirect to `to` that carries a flash message to the next page
    /// (engine_core::flash: shown once, in a polite live region).
    pub(crate) fn flash_to(&self, to: &str, f: engine_core::flash::Flash) -> Response {
        let mut r = see_other(to);
        r.headers_mut().append(
            axum::http::header::SET_COOKIE,
            engine_core::flash::set_cookie(&f, self.auth().config().cookie_secure),
        );
        r
    }

    /// `/account/recheck/`, then back to `next` (g2a).
    pub(crate) fn recheck_redirect(next: &str) -> Response {
        see_other(&format!("/account/recheck/?next={}", url_encode(next)))
    }

    /// Role and security changes need a credential check within the last
    /// few minutes (`engine_auth::recheck::CHANGE_MINUTES`).
    pub(crate) fn change_recheck(s: &Session, next: &str) -> Option<Response> {
        (!s.checked_within(engine_auth::recheck::CHANGE_MINUTES))
            .then(|| Self::recheck_redirect(next))
    }

    /// Publishing needs a credential check within the site's policy (R17,
    /// default 4 hours): `Some` response (the way to the re-check) when
    /// one is due.
    pub(crate) async fn publish_recheck(&self, s: &Session, next: &str) -> Option<Response> {
        match self.auth().may_publish_now(s).await {
            Ok(true) => None,
            Ok(false) => Some(Self::recheck_redirect(next)),
            Err(e) => Some(self.error(s, e)),
        }
    }

    /// Who a change is made by: the signed-in user, with the request's id
    /// (the audit log's actor; the revision's author).
    pub(crate) fn actor(s: &Session, headers: &HeaderMap) -> engine_content::store::Actor {
        engine_content::store::Actor::admin(
            &s.user.email,
            engine_content::lifecycle::request_id(
                headers.get("x-request-id").and_then(|v| v.to_str().ok()),
            ),
        )
    }
}

/// Merge two map values (right wins).
pub(crate) fn merge(a: Value, b: Value) -> Value {
    let mut m = engine_core::templates::value_map(&a);
    m.extend(engine_core::templates::value_map(&b));
    Value::from(m)
}

/// Page numbers for a list footer.
#[derive(Debug, Serialize)]
pub(crate) struct Pager {
    pub page: i64,
    pub pages: i64,
    pub total: i64,
    pub prev: Option<String>,
    pub next: Option<String>,
}

impl Pager {
    pub fn new(page: i64, total: i64, href: impl Fn(i64) -> String) -> Self {
        let pages = ((total + PER_PAGE - 1) / PER_PAGE).max(1);
        let page = page.clamp(1, pages);
        Pager {
            page,
            pages,
            total,
            prev: (page > 1).then(|| href(page - 1)),
            next: (page < pages).then(|| href(page + 1)),
        }
    }

    pub fn offset(&self) -> i64 {
        (self.page - 1) * PER_PAGE
    }
}

/// The `/admin/` routes. Merge with [`engine_auth::web::router`] (same
/// [`Web`]) so sign-in and the assets exist.
pub fn router(admin: Admin) -> Router {
    let r = Router::new()
        .route("/admin", get(|| async { see_other("/admin/") }))
        .route("/admin/", get(content::dashboard))
        .route("/admin/content/{ty}/", get(content::list))
        .route(
            "/admin/content/{ty}/new/",
            get(content::new_form).post(content::create),
        )
        .route(
            "/admin/content/{ty}/{id}/",
            get(content::edit_form).post(content::save),
        )
        .route(
            "/admin/content/{ty}/{id}/staged/",
            get(content::staged_form).post(content::staged_save),
        )
        .route(
            "/admin/content/{ty}/{id}/delete/",
            get(content::delete_form).post(content::delete),
        )
        .route("/admin/content/{ty}/{id}/archive/", post(archive::act))
        .route("/admin/content/{ty}/{id}/kept-drafts/", get(archive::kept))
        .route(
            "/admin/content/{ty}/{id}/kept-drafts/{version}/",
            get(archive::kept_one),
        )
        .route(
            "/admin/content/{ty}/{id}/revisions/",
            get(content::revisions),
        )
        .route(
            "/admin/content/{ty}/{id}/translate/",
            post(translations::create),
        )
        .route(
            "/admin/content/{ty}/{id}/translations/",
            get(translations::compare),
        )
        .route("/admin/translations/", get(translations::status))
        .route(
            "/admin/translations/export/",
            get(translation_files::export),
        )
        .route(
            "/admin/translations/import/",
            get(translation_files::import_form)
                .post(translation_files::import_preview)
                .layer(axum::extract::DefaultBodyLimit::max(
                    engine_content::xliff::Limits::for_machine().max_bytes + 64 * 1024,
                )),
        )
        .route(
            "/admin/translations/import/apply/",
            post(translation_files::import_apply),
        )
        .route(
            "/admin/environments/",
            get(environments_web::form)
                .post(environments_web::preview)
                .layer(axum::extract::DefaultBodyLimit::max(
                    environments::Limits::for_machine().max_bytes + 64 * 1024,
                )),
        )
        .route("/admin/environments/apply/", post(environments_web::apply))
        .route(
            "/admin/sharing/",
            get(sharing_web::page).post(sharing_web::act),
        )
        .route(
            "/admin/sharing/{type}/{id}/",
            get(sharing_web::item).post(sharing_web::item_act),
        )
        .route(
            "/admin/content/{ty}/{id}/revisions/{version}/",
            get(content::revision),
        )
        .route(
            "/admin/content/{ty}/{id}/revisions/{version}/restore/",
            post(content::restore),
        )
        .route("/admin/api/items/{ty}/{id}/", get(blocksapi::get_item))
        .route(
            "/admin/api/items/{ty}/{id}/blocks/{field}/",
            axum::routing::put(blocksapi::put_blocks),
        )
        .route("/admin/taxonomy/", get(content::vocabularies))
        .route("/admin/taxonomy/{vocab}/", get(content::terms))
        .route("/admin/taxonomy/{vocab}/{id}/", post(content::rename_term))
        .route(
            "/admin/taxonomy/{vocab}/{id}/delete/",
            post(content::delete_term),
        )
        .route("/admin/users/", get(people::users))
        .route(
            "/admin/users/new/",
            get(people::new_user_form).post(people::create_user),
        )
        .route(
            "/admin/users/{id}/",
            get(people::user_form).post(people::save_user),
        )
        .route("/admin/users/{id}/reset/", post(people::send_reset))
        .route("/admin/users/{id}/sessions/", post(people::end_sessions))
        .route("/admin/users/{id}/totp-off/", post(people::user_totp_off))
        .route("/admin/profile/", get(people::profile))
        .route("/admin/security/", get(security::page).post(security::save))
        .route("/admin/profile/password/", post(people::change_password))
        .route("/admin/profile/totp/", post(people::enable_totp))
        .route("/admin/profile/totp/disable/", post(people::disable_totp));
    let r = design::routes(r);
    #[cfg(feature = "roles")]
    let r = r
        .route("/admin/security/scim/", post(security::new_token))
        .route(
            "/admin/security/scim/{id}/revoke/",
            post(security::revoke_token),
        )
        .route("/admin/security/groups/", post(security::add_group))
        .route(
            "/admin/security/roles/{name}/",
            get(security::policy_page).post(security::save_policy),
        )
        .route(
            "/admin/security/groups/{id}/delete/",
            post(security::delete_group),
        );
    #[cfg(feature = "roles")]
    let r = r
        .route("/admin/role-requests/", get(rolechanges::page))
        .route(
            "/admin/role-requests/{id}/approve/",
            post(rolechanges::approve),
        )
        .route(
            "/admin/role-requests/{id}/cancel/",
            post(rolechanges::cancel),
        )
        .route(
            "/admin/role-requests/{id}/confirm/",
            get(rolechanges::confirm_page).post(rolechanges::confirm),
        )
        .route(
            "/admin/role-choice/",
            get(rolechanges::choice_page).post(rolechanges::choose),
        )
        .route("/admin/roles/", get(people::roles))
        .route(
            "/admin/roles/new/",
            get(people::new_role_form).post(people::create_role),
        )
        .route(
            "/admin/roles/{name}/",
            get(people::role_form).post(people::save_role),
        )
        .route("/admin/roles/{name}/delete/", post(people::delete_role));
    #[cfg(feature = "workflow")]
    let r = r
        .route("/admin/content/{ty}/{id}/preview/", get(workflow::preview))
        .route("/admin/content/{ty}/{id}/review/", post(workflow::review))
        .route("/admin/review/", get(workflow::queue))
        .route(
            "/admin/workflows/",
            get(workflowdefs::list).post(workflowdefs::save),
        )
        .route(
            "/admin/releases/",
            get(releases::list).post(releases::create),
        )
        .route(
            "/admin/releases/{id}/",
            get(releases::detail).post(releases::act),
        )
        .route(
            "/admin/schedule/{ty}/{id}/",
            get(releases::item_schedule).post(releases::item_schedule_set),
        )
        .route("/admin/releases/{id}/preview/", get(releases::preview))
        .route(
            "/admin/releases/{id}/preview/{*path}",
            get(releases::preview),
        );
    #[cfg(feature = "forms")]
    let r = r
        .route("/admin/forms/", get(formsadmin::list))
        .route(
            "/admin/forms/new/",
            get(formsadmin::new_form).post(formsadmin::create),
        )
        .route("/admin/forms/{name}/", get(formsadmin::submissions))
        .route("/admin/forms/{name}/export.csv", get(formsadmin::export))
        .route(
            "/admin/forms/{name}/edit/",
            get(formsadmin::edit_form).post(formsadmin::save),
        )
        .route(
            "/admin/forms/{name}/retention/",
            post(formsadmin::set_retention),
        )
        .route("/admin/forms/{name}/delete/", post(formsadmin::delete))
        .route(
            "/admin/forms/{name}/submissions/{id}/",
            get(formsadmin::submission),
        )
        .route(
            "/admin/forms/{name}/submissions/{id}/delete/",
            post(formsadmin::delete_submission),
        );
    #[cfg(feature = "forms")]
    let r = consents::routes(moderation::routes(r));
    #[cfg(feature = "media")]
    let r = match admin.media() {
        Some(m) => media::routes(r, m.config().max_bytes()),
        None => r,
    };
    let r = r
        .route("/admin/audit/", get(audit::list))
        .route("/admin/holds/", get(holds::list).post(holds::set))
        .route("/admin/holds/{id}/lift/", post(holds::lift))
        .route("/admin/readings/", get(readings::page));
    #[cfg(feature = "jobs")]
    let r = r
        .route("/admin/privacy/", get(privacy::list).post(privacy::start))
        .route("/admin/privacy/{id}/", get(privacy::show))
        .route("/admin/privacy/{id}/erase/", post(privacy::erase))
        .route("/admin/privacy/{id}/download/", get(privacy::download));
    #[cfg(feature = "jobs")]
    let r = if admin.jobs().is_some() {
        maintenance::routes(jobs::routes(r)).route("/admin/webhooks/", get(webhooks::list))
    } else {
        r
    };
    #[cfg(feature = "payments")]
    let r = if admin.orders().is_some() {
        orders::routes(r)
    } else {
        r
    };
    #[cfg(feature = "api")]
    let r = if admin.api_tokens().is_some() {
        apitokens::routes(r)
    } else {
        r
    };
    #[cfg(feature = "oauth")]
    let r = if admin.oauth().is_some() {
        apps::routes(r)
    } else {
        r
    };
    #[cfg(feature = "visual-editor")]
    let r = editor::routes(r);
    let r = contrib::routes(r);
    r.with_state(admin)
        .layer(axum::middleware::from_fn(engine_core::flash::layer))
}
