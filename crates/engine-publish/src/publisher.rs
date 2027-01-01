//! The publisher: re-renders pages when content changes.
//!
//! Flow for a batch of changes (from the change log, after a NOTIFY):
//!
//! 1. each changed item or term gives cache tags (`i:article:3`,
//!    `c:article`; `s:<type>` for singletons; `i:topics:7`, `c:topics` for
//!    terms) and the path where it lives now, if it is published;
//! 2. the tag index turns the tags into the paths whose last render read
//!    that data;
//! 3. each path is resolved against the route table: a `publish` route is
//!    rendered and written atomically, and its new tags are recorded; a path
//!    that no longer resolves (unpublished, deleted, renamed slug) is
//!    deleted and dropped from the index. `build` routes are never touched.
//!
//! Every other file is left alone, so an edit rewrites only the pages that
//! carry the edited item's tags.
//!
//! The publisher's methods are synchronous and block on the database; call
//! them from `spawn_blocking` (or a plain thread), not an async worker.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use anyhow::{Context, Result};
use engine_content::ContentSite;
use engine_core::builder::{BuildReport, Renderer};
use engine_core::config::RenderMode;
use engine_core::routes::{Route, output_file};
use engine_core::tags::CacheTag;
use serde::Serialize;
use tokio::sync::broadcast;

use crate::index::{PageEntry, TagIndex};
use crate::target::{FileCheck, PublishTarget};

/// What one publish batch did.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct PublishReport {
    /// Why it ran: `changes 12..14`, `rebuild`, `miss /x/`.
    pub reason: String,
    /// Tags that triggered it.
    pub tags: Vec<String>,
    /// URL paths re-rendered and written.
    pub rendered: Vec<String>,
    /// URL paths re-rendered to the same bytes as their last published
    /// version and therefore not written again (only for targets that
    /// skip unchanged pages, such as a bucket: no upload, no invalidation).
    pub unchanged: Vec<String>,
    /// URL paths whose files were removed.
    pub deleted: Vec<String>,
    /// Paths that failed to render (their old file is kept).
    pub errors: Vec<String>,
    pub elapsed_ms: u128,
}

impl PublishReport {
    pub fn is_empty(&self) -> bool {
        self.rendered.is_empty() && self.deleted.is_empty() && self.errors.is_empty()
    }

    /// One line for logs.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "publish ({}): {} rendered, {} deleted",
            self.reason,
            self.rendered.len(),
            self.deleted.len()
        );
        if !self.unchanged.is_empty() {
            s.push_str(&format!(", {} unchanged", self.unchanged.len()));
        }
        if !self.errors.is_empty() {
            s.push_str(&format!(", {} FAILED", self.errors.len()));
        }
        s.push_str(&format!(" in {} ms", self.elapsed_ms));
        if !self.tags.is_empty() {
            s.push_str(&format!(" [{}]", self.tags.join(" ")));
        }
        for p in &self.rendered {
            s.push_str(&format!("\n  wrote   {p}"));
        }
        for p in &self.deleted {
            s.push_str(&format!("\n  deleted {p}"));
        }
        for e in &self.errors {
            s.push_str(&format!("\n  error   {e}"));
        }
        s
    }
}

pub use engine_core::builder::sha256_hex;

/// The reason of the event [`Publisher::clear_caches`] sends: the server
/// drops its whole fragment cache and live regions fetch again; nothing
/// is purged at the CDN.
pub const CACHES_CLEARED: &str = "caches cleared";

/// The error of publishing work asked of a process that does not hold the
/// publish leader lock (another engine process on the database does).
pub const NOT_LEADER: &str =
    "this engine process does not hold the publish lock (another one publishes)";

/// When a rendered page is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Write {
    /// Unless the target skips unchanged pages and the tag index holds
    /// these bytes.
    Normal,
    /// Always (the manifest repair: the index may hold these bytes while
    /// the file does not).
    Always,
    /// Only if the file at the target is not these bytes (the tag index
    /// rebuild: renders everything, rewrites only what differs).
    IfDiffers,
}

/// What the manifest check found ([`Publisher::verify`]).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Verified {
    /// Published files the tag index lists.
    pub checked: usize,
    pub missing: Vec<String>,
    pub damaged: Vec<String>,
    /// Files the target can't read back (a bucket).
    pub unknown: usize,
    /// The repair's batch (empty when nothing needed it, or without
    /// `repair`).
    pub report: PublishReport,
}

impl Verified {
    /// One line for logs and the job's record.
    pub fn summary(&self) -> String {
        let mut s = format!(
            "manifest check: {} file(s), {} missing, {} damaged",
            self.checked,
            self.missing.len(),
            self.damaged.len()
        );
        if self.unknown > 0 {
            s.push_str(&format!(", {} not readable on this target", self.unknown));
        }
        if !self.report.rendered.is_empty() || !self.report.errors.is_empty() {
            s.push_str(&format!(
                "; repaired {}, {} failed",
                self.report.rendered.len(),
                self.report.errors.len()
            ));
        }
        s
    }
}

/// Batches of more pages than this render from one content snapshot.
const BULK_FROM: usize = 16;
/// Deferred page writes are flushed in groups of this many.
const FLUSH_EVERY: usize = 64;

pub struct Publisher {
    /// Swapped by [`Publisher::reload`] when templates change.
    renderer: RwLock<Arc<Renderer>>,
    content: ContentSite,
    index: TagIndex,
    target: Box<dyn PublishTarget>,
    rt: tokio::runtime::Handle,
    /// Serialises this process's own writes (the leader lock is re-entrant
    /// per session, so it cannot).
    lock: Mutex<()>,
    /// The publish leader lock (`engine serve`): only the process holding
    /// it publishes; `None` (commands, tests) publishes unconditionally.
    leader: RwLock<Option<engine_db::leader::Leader>>,
    events: broadcast::Sender<PublishReport>,
    /// Paused by an operator (the control room): changes wait in the
    /// change log, the cursor stays, and they are published on resume.
    paused: std::sync::atomic::AtomicBool,
    /// The server's compartments: feeds, the sitemap, social cards and
    /// the redirect file are written in `sharing` (`None`: commands and
    /// tests, where only their panics are caught).
    compartments: RwLock<Option<Arc<engine_core::compartments::Registry>>>,
    /// The local output folder, where the redirect file goes (with a
    /// bucket target too: `engine serve` answers redirects from it).
    local_output: RwLock<Option<std::path::PathBuf>>,
    /// Cards drawn (or found current) by this process, by file: a target
    /// that cannot read back (a bucket) draws each card once.
    cards: Mutex<std::collections::HashMap<std::path::PathBuf, String>>,
    /// URL paths of files written beside the pages during a batch (cards),
    /// for the batch's CDN invalidation.
    extra_changed: Mutex<Vec<String>>,
}

impl Publisher {
    pub fn new(
        renderer: Renderer,
        content: ContentSite,
        index: TagIndex,
        target: Box<dyn PublishTarget>,
        rt: tokio::runtime::Handle,
    ) -> Self {
        let (events, _) = broadcast::channel(64);
        Publisher {
            renderer: RwLock::new(Arc::new(renderer)),
            content,
            index,
            target,
            rt,
            lock: Mutex::new(()),
            leader: RwLock::new(None),
            events,
            paused: std::sync::atomic::AtomicBool::new(false),
            compartments: RwLock::new(None),
            local_output: RwLock::new(None),
            cards: Mutex::new(std::collections::HashMap::new()),
            extra_changed: Mutex::new(Vec::new()),
        }
    }

    /// Run the `sharing` work (feeds, sitemap, cards, redirects) in the
    /// server's compartment (`engine serve` calls this).
    pub fn set_compartments(&self, reg: Arc<engine_core::compartments::Registry>) {
        *self.compartments.write().unwrap_or_else(|p| p.into_inner()) = Some(reg);
    }

    /// Where the redirect file is written.
    pub fn set_local_output(&self, dir: std::path::PathBuf) {
        *self.local_output.write().unwrap_or_else(|p| p.into_inner()) = Some(dir);
    }

    fn sharing<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let reg = self
            .compartments
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        engine_core::compartments::isolated(
            reg.as_ref(),
            engine_core::compartments::Compartment::Sharing,
            f,
        )
    }

    /// Draw the cards a page asked for, unless the published copy already
    /// shows the same (its hash). A card that fails keeps its last good
    /// copy; the error is the batch's to report.
    fn write_cards(&self, cards: &[engine_core::cards::Request]) -> Vec<String> {
        let mut errors = Vec::new();
        for card in cards {
            let known = self
                .cards
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&card.rel)
                .cloned();
            if known.as_deref() == Some(card.hash.as_str()) {
                continue;
            }
            let current = self
                .target
                .read_head(&card.rel, engine_core::cards::HEAD_BYTES)
                .and_then(|h| engine_core::cards::hash_in(&h));
            if current.as_deref() != Some(card.hash.as_str()) {
                let drawn = self.sharing(|| {
                    let png = engine_core::cards::draw(card)?;
                    self.target.put(&card.rel, &png)
                });
                if drawn.is_ok() {
                    self.extra_changed
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(format!("/{}", card.rel.to_string_lossy()));
                }
                if let Err(e) = drawn {
                    errors.push(format!(
                        "{}: {e:#} (its last good copy is kept)",
                        card.rel.display()
                    ));
                    continue;
                }
            }
            self.cards
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(card.rel.clone(), card.hash.clone());
        }
        errors
    }

    /// Write `sitemap.xml` for the pages now published: the tag index's
    /// pages (with `add` and without `gone`, a batch not yet recorded) and
    /// the `build` routes. Called when a batch added or removed a page,
    /// before its CDN invalidation; `true` when the file changed.
    fn write_sitemap(&self, add: &[PageEntry], gone: &[String]) -> Result<Vec<String>> {
        let renderer = self.renderer();
        let base = renderer.config().site.base_url.clone();
        if base.is_empty() {
            return Ok(Vec::new());
        }
        self.sharing(|| {
            let mut paths: BTreeSet<String> = self
                .block_on(self.index.sitemap_paths())?
                .into_iter()
                .collect();
            for g in gone {
                paths.remove(g);
            }
            // Fallback pages are another language's content: not listed
            // (and one that became a page of its own is listed again).
            for e in add {
                if e.tags.iter().any(|t| t == engine_core::tags::FALLBACK_TAG) {
                    paths.remove(&e.path);
                } else {
                    paths.insert(e.path.clone());
                }
            }
            paths.extend(
                renderer
                    .static_routes()?
                    .into_iter()
                    .filter(|r| r.mode == RenderMode::Build)
                    .map(|r| r.path),
            );
            // One file, or (a multilingual site) an index and one per
            // language.
            let mut changed = Vec::new();
            for (rel, xml) in engine_core::builder::sitemaps(
                &base,
                &renderer.i18n().locales,
                paths.iter().map(String::as_str),
            ) {
                if self.target.is_current(Path::new(&rel), xml.as_bytes()) {
                    continue;
                }
                self.target.put(Path::new(&rel), xml.as_bytes())?;
                changed.push(format!("/{rel}"));
            }
            Ok(changed)
        })
    }

    /// The batch's changed paths plus what was written beside its pages.
    fn with_extras(&self, mut changed: Vec<String>) -> Vec<String> {
        changed.extend(
            self.extra_changed
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .drain(..),
        );
        changed
    }

    /// Write the redirect file from the database (a change to the
    /// redirects, and at start).
    pub fn write_redirects(&self) -> Result<bool> {
        let Some(dir) = self
            .local_output
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        else {
            return Ok(false);
        };
        let r = engine_content::redirects::Redirects::new(self.content.store().db().clone());
        self.sharing(|| self.block_on(r.write_file(&dir)))
    }

    /// The current renderer (also used for `request`-mode pages).
    pub fn renderer(&self) -> Arc<Renderer> {
        self.renderer
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Replace the renderer (templates or Markdown changed) and re-render
    /// every page with it.
    ///
    /// The new renderer's assets (engine files, component files, `static/`
    /// files under their own and their content-hashed names) are written
    /// first, so no page ever links a file that is not there yet. Files that
    /// are already current are left alone; old hashed names are kept, for
    /// pages and browsers that still link them.
    pub fn reload(&self, renderer: Renderer) -> Result<PublishReport> {
        self.write_assets_of(&renderer)?;
        *self.renderer.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(renderer);
        if !self.is_leader() {
            // The leader re-renders; this process drops what it cached.
            let r = PublishReport {
                reason: "templates changed".into(),
                ..Default::default()
            };
            let _ = self.events.send(r.clone());
            return Ok(r);
        }
        let mut r = self.rebuild_all()?;
        r.reason = "templates changed".into();
        Ok(r)
    }

    /// Write the current renderer's assets (see [`Self::reload`]): at
    /// start, so files edited since the last build are there under the
    /// names pages rendered from now on link.
    pub fn write_assets(&self) -> Result<()> {
        self.write_assets_of(&self.renderer())
    }

    fn write_assets_of(&self, renderer: &Renderer) -> Result<()> {
        let _g = self.guard();
        let put = |rel: &std::path::Path, body: &[u8]| -> Result<()> {
            if self.target.is_current(rel, body) {
                return Ok(());
            }
            self.target.put(rel, body)
        };
        for (path, body) in renderer.ui_assets() {
            put(std::path::Path::new(path.trim_start_matches('/')), &body)?;
        }
        renderer.for_each_static_file(put)
    }

    /// Receive a report after every batch that did something.
    pub fn subscribe(&self) -> broadcast::Receiver<PublishReport> {
        self.events.subscribe()
    }

    /// Whether missing pages may be rendered on request (not with a
    /// bucket target).
    pub fn renders_on_miss(&self) -> bool {
        self.target.render_on_miss()
    }

    /// The target's name (`disk`, `s3`).
    pub fn target_name(&self) -> &str {
        self.target.name()
    }

    pub fn index(&self) -> &TagIndex {
        &self.index
    }

    fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        self.rt.block_on(f)
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The guard for publishing work: refused unless this process holds the
    /// leader lock (when it has one). Checked after taking the local guard,
    /// so a batch never starts after the lease was lost.
    fn lead(&self) -> Result<std::sync::MutexGuard<'_, ()>> {
        let g = self.guard();
        if !self.is_leader() {
            anyhow::bail!(NOT_LEADER);
        }
        Ok(g)
    }

    /// Publish only while `leader` leads (`engine serve` with several
    /// engine processes on one database).
    pub fn set_leader(&self, leader: engine_db::leader::Leader) {
        *self.leader.write().unwrap_or_else(|p| p.into_inner()) = Some(leader);
    }

    /// Whether this process may publish now.
    pub fn is_leader(&self) -> bool {
        self.leader
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_none_or(|l| l.is_leader())
    }

    /// The leader lock, if this publisher has one.
    pub fn leader(&self) -> Option<engine_db::leader::Leader> {
        self.leader
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Tell subscribers: the log printer, and the `request` mode's
    /// fragment cache, which evicts by the changed tags even when no
    /// published page was affected.
    fn emit(&self, report: &PublishReport) {
        if !report.is_empty() || !report.tags.is_empty() {
            let _ = self.events.send(report.clone());
        }
    }

    /// Render one route, write it, and record its tags if it is a publish
    /// route. Returns `false` if the target skips unchanged pages and the
    /// bytes equal the last published version (nothing was written).
    fn publish_route(&self, route: &Route) -> Result<bool> {
        let mut marks = Vec::new();
        let (entry, written) = self.render_route_into(route, None, &mut marks, Write::Normal)?;
        self.write_marks(marks)?;
        if let Some(e) = entry {
            self.block_on(self.index.record(&e))?;
        }
        Ok(written)
    }

    /// `[cache.cdn]`: record the surrogate keys of pages just written, for
    /// the front door (after the pages themselves, so a copy fetched in
    /// between carries its old keys, which the batch's purge names).
    fn write_marks(&self, marks: Vec<(std::path::PathBuf, Vec<String>)>) -> Result<()> {
        if marks.is_empty() {
            return Ok(());
        }
        let renderer = self.renderer();
        let cdn = &renderer.config().cache.cdn;
        let cc = cdn.shared_cache_control();
        for (output, tags) in marks {
            let keys = engine_core::cdn::KeyHeaders::new(&cdn.page_keys(&tags), cc.clone());
            self.target.put_keys(&output, &keys)?;
        }
        Ok(())
    }

    /// Render one route and write it unless the target skips unchanged
    /// pages and these bytes are already published, with the write
    /// deferred into `pending` when given (written later by
    /// [`Self::flush`], several files at once). Returns the tag index entry
    /// to record if it is a publish route (batches record theirs in one
    /// transaction) and whether anything was written. With `[cache.cdn]`
    /// on, the page's output and tags go into `marks` (for
    /// [`Self::write_marks`] once it is written).
    fn render_route_into(
        &self,
        route: &Route,
        pending: Option<&mut Vec<(std::path::PathBuf, Vec<u8>)>>,
        marks: &mut Vec<(std::path::PathBuf, Vec<String>)>,
        write: Write,
    ) -> Result<(Option<PageEntry>, bool)> {
        let renderer = self.renderer();
        let is_feed = renderer
            .route_config(route)
            .is_some_and(|rc| rc.feed.is_some());
        // A feed is the `sharing` compartment's: refused while it is
        // degraded (its last copy stays), its failures counted there.
        let (html, tags, cards) = if is_feed {
            self.sharing(|| renderer.render_for_publish(route))?
        } else {
            renderer.render_for_publish(route)?
        };
        for e in self.write_cards(&cards) {
            eprintln!("social card: {e}");
        }
        let tags: Vec<String> = tags.iter().map(ToString::to_string).collect();
        if renderer.config().cache.cdn.enabled {
            marks.push((route.output.clone(), tags.clone()));
        }
        let body = html.as_bytes();
        let sha256 = sha256_hex(body);
        let publish = route.mode == RenderMode::Publish;
        let unchanged = match write {
            Write::Always => false,
            Write::IfDiffers => self.target.check(&route.output, &sha256) == FileCheck::Intact,
            Write::Normal => {
                self.target.skip_unchanged()
                    && if publish {
                        // The tag index knows the hash of the last published bytes.
                        self.block_on(self.index.sha256_of(&route.path))?.as_deref()
                            == Some(sha256.as_str())
                    } else {
                        // `build` routes are not indexed; ask the target.
                        self.target.is_current(&route.output, body)
                    }
            }
        };
        if !unchanged {
            match pending {
                Some(p) => p.push((route.output.clone(), body.to_vec())),
                None => self.target.put(&route.output, body)?,
            }
        }
        let entry = publish.then(|| PageEntry {
            path: route.path.clone(),
            output: route.output.to_string_lossy().to_string(),
            sha256,
            tags,
        });
        Ok((entry, !unchanged))
    }

    /// Write the deferred files (the target compresses and writes them on
    /// as many threads as it finds useful).
    fn flush(&self, pending: &mut Vec<(std::path::PathBuf, Vec<u8>)>) -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }
        let files = std::mem::take(pending);
        self.target.put_many(&files)
    }

    /// Re-render `paths` (publish routes only), delete the ones that no
    /// longer exist. `first` are rendered before the rest: the changed
    /// items' own pages, so the page an editor just saved is live after one
    /// render, not after the whole batch.
    ///
    /// A batch of more than [`BULK_FROM`] pages renders from one in-memory
    /// snapshot of the content (as `engine build` does), taken after the
    /// first pages: an edit of an article that every article page lists
    /// ("related", `c:article`) re-renders hundreds of pages, and reading
    /// the database once per lookup made such a batch take seconds.
    fn publish_paths(
        &self,
        paths: BTreeSet<String>,
        first: &BTreeSet<String>,
        advance: Option<i64>,
        report: &mut PublishReport,
        write: Write,
    ) -> Result<()> {
        let mut entries = Vec::new();
        let mut pending = Vec::new();
        let mut marks = Vec::new();
        let renderer = self.renderer();
        let mut bulk = None;
        let ordered: Vec<String> = first
            .iter()
            .filter(|p| paths.contains(*p))
            .cloned()
            .chain(paths.iter().filter(|p| !first.contains(*p)).cloned())
            .collect();
        let n_first = first.iter().filter(|p| paths.contains(*p)).count();
        // Out of storage: nothing more is rendered, but pages that are gone
        // are still removed. The cursor then stays, so the changes are
        // published once there is room again.
        let mut full = None;
        for (i, path) in ordered.into_iter().enumerate() {
            if i == n_first && paths.len() > BULK_FROM && bulk.is_none() {
                bulk = Some(renderer.bulk()?);
            }
            let route = match self.renderer().resolve_path(&path) {
                Ok(r) => r,
                Err(e) => {
                    report.errors.push(format!("{path}: {e:#}"));
                    continue;
                }
            };
            match route {
                Some(route) if route.mode == RenderMode::Publish => {
                    if full.is_some() {
                        continue;
                    }
                    // The first pages are written at once; the rest are
                    // written (and compressed) several at a time.
                    let defer = (i >= n_first).then_some(&mut pending);
                    let rendered =
                        caught(|| self.render_route_into(&route, defer, &mut marks, write));
                    if pending.len() >= FLUSH_EVERY {
                        match self.flush(&mut pending) {
                            Err(e) if engine_core::storage::is_full(&e) => full = Some(e),
                            r => r?,
                        }
                    }
                    match rendered {
                        Ok((e, written)) => {
                            entries.extend(e);
                            if written {
                                report.rendered.push(route.path);
                            } else {
                                report.unchanged.push(route.path);
                            }
                        }
                        Err(e) if engine_core::storage::is_full(&e) => full = Some(e),
                        Err(e) => report.errors.push(format!("{path}: {e:#}")),
                    }
                }
                Some(_) => {} // a `build` route: only `engine build` writes it
                None => {
                    self.target.delete(&output_file(&path))?;
                    self.target.delete_keys(&output_file(&path))?;
                    self.block_on(self.index.remove(&path))?;
                    report.deleted.push(path);
                }
            }
        }
        if let Some(e) = full {
            return Err(e.context("publishing waits for storage space"));
        }
        self.flush(&mut pending)?;
        self.write_marks(marks)?;
        drop(bulk);
        // A page that appears or goes changes the sitemap. One that a reader
        // asked for before this batch is in the index already, and due.
        let rendered: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
        let due = self.block_on(self.index.sitemap_due(&rendered))?;
        let mut changed = report.rendered.clone();
        changed.extend(report.deleted.iter().cloned());
        let mut listed = Vec::new();
        if !due.is_empty() || !report.deleted.is_empty() {
            match self.write_sitemap(&entries, &report.deleted) {
                Ok(files) => {
                    changed.extend(files);
                    listed = due;
                }
                Err(e) => report
                    .errors
                    .push(format!("sitemap.xml: {e:#} (its last copy is kept)")),
            }
        }
        let changed = self.with_extras(changed);
        self.target.finish_batch(&changed)?;
        // The batch's index entries and, for a batch of changes, the
        // cursor past them: one transaction, one disk sync. After the
        // target's batch end (a CDN invalidation): if that fails, nothing
        // is recorded and the changes are published again.
        self.block_on(self.index.record_many_and_advance(&entries, advance))?;
        self.block_on(self.index.sitemap_done(&listed))?;
        Ok(())
    }

    /// Pause or resume publishing (the control room's lever). While
    /// paused, [`Publisher::process_pending`] publishes nothing and keeps
    /// the cursor, so every change is published after the resume.
    pub fn set_paused(&self, on: bool) {
        self.paused.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn paused(&self) -> bool {
        self.paused.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Publish everything the change log holds past the cursor (nothing
    /// while paused).
    pub fn process_pending(&self) -> Result<PublishReport> {
        if self.paused() {
            return Ok(PublishReport::default());
        }
        let _g = self.lead()?;
        let started = Instant::now();
        let cursor = self.block_on(self.index.cursor())?;
        let changes = self.block_on(self.index.pending(cursor, 10_000))?;
        let Some(last) = changes.last().map(|c| c.id) else {
            return Ok(PublishReport::default());
        };
        let mut report = PublishReport {
            reason: format!("changes {}..{}", changes[0].id, last),
            ..Default::default()
        };
        let mut tags = BTreeSet::new();
        let mut own = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut redirects = false;
        for c in &changes {
            if c.content_type == engine_content::redirects::CHANGE_KIND {
                redirects = true;
                continue;
            }
            if !seen.insert((c.content_type.clone(), c.item_id)) {
                continue;
            }
            tags.extend(self.content.tags_for_change(&c.content_type, c.item_id));
            own.extend(self.content.current_paths(&c.content_type, c.item_id)?);
        }
        let tag_strings: Vec<String> = tags.iter().map(ToString::to_string).collect();
        let mut paths = own.clone();
        paths.extend(self.block_on(self.index.lookup(&tag_strings))?);
        report.tags = tag_strings;
        // Advance even if some pages failed: their old files stay, the
        // errors are reported, and a later `engine rebuild` retries them.
        // Not advancing would retry a broken template on every change.
        if redirects {
            match self.write_redirects() {
                Ok(true) => report
                    .rendered
                    .push(format!("/{}", engine_core::redirects::FILE)),
                Ok(false) => {}
                Err(e) => report.errors.push(format!(
                    "{}: {e:#} (the redirects it had stay)",
                    engine_core::redirects::FILE
                )),
            }
        }
        self.publish_paths(paths, &own, Some(last), &mut report, Write::Normal)?;
        report.elapsed_ms = started.elapsed().as_millis();
        self.emit(&report);
        Ok(report)
    }

    /// Re-render the pages carrying any of `tags`.
    pub fn rebuild_tags(&self, tags: &[CacheTag]) -> Result<PublishReport> {
        let _g = self.lead()?;
        let started = Instant::now();
        let tag_strings: Vec<String> = tags.iter().map(ToString::to_string).collect();
        let mut report = PublishReport {
            reason: "rebuild".into(),
            tags: tag_strings.clone(),
            ..Default::default()
        };
        let paths = self.block_on(self.index.lookup(&tag_strings))?;
        self.publish_paths(
            paths.into_iter().collect(),
            &BTreeSet::new(),
            None,
            &mut report,
            Write::Normal,
        )?;
        report.elapsed_ms = started.elapsed().as_millis();
        self.emit(&report);
        Ok(report)
    }

    /// Re-render every route in place (build and publish), refresh the tag
    /// index, and delete published files whose routes are gone.
    pub fn rebuild_all(&self) -> Result<PublishReport> {
        self.rebuild_all_with("rebuild", Write::Normal)
    }

    /// Rebuild the tag index: render every route as [`Self::rebuild_all`]
    /// does and record its tags and hash afresh, but write only the files
    /// whose bytes differ at the target (reason `reindex`).
    pub fn rebuild_index(&self) -> Result<PublishReport> {
        self.rebuild_all_with("reindex", Write::IfDiffers)
    }

    /// The manifest check: every file the tag index lists, against the
    /// hash it recorded. With `repair`, the missing and damaged ones are
    /// rendered and written again (reason `repair`).
    pub fn verify(&self, repair: bool) -> Result<Verified> {
        let _g = self.lead()?;
        let started = Instant::now();
        let mut v = Verified::default();
        for (path, output, sha256) in self.block_on(self.index.all_hashed())? {
            v.checked += 1;
            match self.target.check(Path::new(&output), &sha256) {
                FileCheck::Intact => {}
                FileCheck::Missing => v.missing.push(path),
                FileCheck::Damaged => v.damaged.push(path),
                FileCheck::Unknown => v.unknown += 1,
            }
        }
        if repair && (!v.missing.is_empty() || !v.damaged.is_empty()) {
            v.report.reason = "repair".into();
            let paths: BTreeSet<String> = v.missing.iter().chain(&v.damaged).cloned().collect();
            self.publish_paths(paths, &BTreeSet::new(), None, &mut v.report, Write::Always)?;
            v.report.elapsed_ms = started.elapsed().as_millis();
            self.emit(&v.report);
        }
        Ok(v)
    }

    /// Tell the server to drop its render caches (the fragment cache and
    /// the request pages' ETags; live regions fetch again): an event with
    /// reason [`CACHES_CLEARED`]. Published files are not touched.
    pub fn clear_caches(&self) {
        let _ = self.events.send(PublishReport {
            reason: CACHES_CLEARED.into(),
            ..Default::default()
        });
    }

    fn rebuild_all_with(&self, reason: &str, write: Write) -> Result<PublishReport> {
        let _g = self.lead()?;
        let started = Instant::now();
        let mut report = PublishReport {
            reason: reason.into(),
            ..Default::default()
        };
        let cursor = self.block_on(self.index.latest_change())?;
        let renderer = self.renderer();
        let _bulk = renderer.bulk()?;
        let routes: Vec<Route> = renderer
            .routes()?
            .into_iter()
            .filter(|r| r.mode != RenderMode::Request)
            .collect();
        let mut live = BTreeSet::new();
        let mut entries = Vec::new();
        let mut pending = Vec::new();
        let mut marks = Vec::new();
        for route in &routes {
            live.insert(route.path.clone());
            let rendered =
                caught(|| self.render_route_into(route, Some(&mut pending), &mut marks, write));
            if pending.len() >= FLUSH_EVERY {
                self.flush(&mut pending)?;
            }
            match rendered {
                Ok((e, written)) => {
                    entries.extend(e);
                    if written {
                        report.rendered.push(route.path.clone());
                    } else {
                        report.unchanged.push(route.path.clone());
                    }
                }
                Err(e) => report.errors.push(format!("{}: {e:#}", route.path)),
            }
        }
        self.flush(&mut pending)?;
        self.write_marks(marks)?;
        self.block_on(self.index.record_many(&entries))?;
        for (path, output) in self.block_on(self.index.all())? {
            let still_publish = routes
                .iter()
                .any(|r| r.path == path && r.mode == RenderMode::Publish);
            if !still_publish {
                if !live.contains(&path) {
                    self.target.delete(Path::new(&output))?;
                    self.target.delete_keys(Path::new(&output))?;
                    report.deleted.push(path.clone());
                }
                self.block_on(self.index.remove(&path))?;
            }
        }
        let mut changed = report.rendered.clone();
        changed.extend(report.deleted.iter().cloned());
        let due = self.block_on(self.index.sitemap_due(&[]))?;
        match self.write_sitemap(&[], &[]) {
            Ok(files) => {
                changed.extend(files);
                self.block_on(self.index.sitemap_done(&due))?;
            }
            Err(e) => report
                .errors
                .push(format!("sitemap.xml: {e:#} (its last copy is kept)")),
        }
        let changed = self.with_extras(changed);
        self.target.finish_batch(&changed)?;
        self.block_on(self.index.advance(cursor))?;
        if let Err(e) = self.write_redirects() {
            report.errors.push(format!(
                "{}: {e:#} (the redirects it had stay)",
                engine_core::redirects::FILE
            ));
        }
        report.elapsed_ms = started.elapsed().as_millis();
        self.emit(&report);
        Ok(report)
    }

    /// Render-on-miss: if `url_path` is a publish route whose file is
    /// missing, render and write it. Returns whether the file now exists.
    pub fn render_missing(&self, url_path: &str) -> Result<bool> {
        let Some(route) = self.renderer().resolve_path(url_path)? else {
            return Ok(false);
        };
        if route.mode != RenderMode::Publish || !self.target.render_on_miss() {
            return Ok(false);
        }
        let _g = self.guard();
        if self.target.exists(&route.output) {
            return Ok(true);
        }
        let started = Instant::now();
        caught(|| self.publish_route(&route))
            .with_context(|| format!("rendering {} on a miss", route.path))?;
        let report = PublishReport {
            reason: format!("miss {}", route.path),
            rendered: vec![route.path.clone()],
            elapsed_ms: started.elapsed().as_millis(),
            ..Default::default()
        };
        self.emit(&report);
        Ok(true)
    }
}

/// `f`, a page's render, with a panic turned into its error: the page
/// fails alone (its old file is kept) and the batch carries on
/// (DECISIONS.md, "Compartments: the core").
fn caught<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => Err(anyhow::anyhow!(
            "the render panicked: {}",
            engine_core::compartments::panic_message(&*p)
        )),
    }
}

/// After `engine build`: index every publish route the build wrote, and set
/// the cursor to `cursor` (the newest change before the build started), all
/// in one transaction.
pub async fn index_build(index: &TagIndex, report: &BuildReport, cursor: i64) -> Result<usize> {
    let mut entries = Vec::new();
    for r in report
        .routes
        .iter()
        .filter(|r| r.mode == RenderMode::Publish)
    {
        let sha256 = if r.sha256.is_empty() {
            let body = std::fs::read(report.output.join(&r.output))
                .with_context(|| format!("reading {}", r.output.display()))?;
            sha256_hex(&body)
        } else {
            r.sha256.clone()
        };
        entries.push(PageEntry {
            path: r.path.clone(),
            output: r.output.to_string_lossy().to_string(),
            sha256,
            tags: r.tags.clone(),
        });
    }
    index.replace_all(&entries, cursor).await?;
    Ok(entries.len())
}
