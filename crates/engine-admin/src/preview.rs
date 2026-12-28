//! Drafts rendered by the site's own templates, for the `workflow`
//! feature's preview page, a release's whole-site preview and the visual
//! editor's live preview.

use std::future::Future;
use std::pin::Pin;

use axum::http::HeaderMap;
use engine_content::quality::{Report, Rules};
use engine_content::store::Item;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Renders a draft with the site's templates (implemented by the CLI,
/// which owns the renderer).
pub trait Preview: Send + Sync {
    /// The page HTML, or `None` if the item's type has no page. With
    /// `block_markers`, blocks drawn by `render_block` are wrapped in
    /// `<!--hammerwright-block:ID-->` comments (the visual editor's preview).
    /// Never cached, never written to disk.
    fn render<'a>(
        &'a self,
        item: &'a Item,
        headers: &'a HeaderMap,
        block_markers: bool,
    ) -> BoxFuture<'a, anyhow::Result<Option<String>>>;

    /// The page at `path` of the whole site with `drafts` shown as
    /// published in place of their stored rows (a release's preview), or
    /// `None` when no page lives there. `key` names the state of the
    /// drafts and of the site's content: a preview made for the same key
    /// may be reused. Never cached for the public, never written to disk.
    fn render_site<'a>(
        &'a self,
        key: String,
        drafts: Vec<Item>,
        path: &'a str,
        headers: &'a HeaderMap,
    ) -> BoxFuture<'a, anyhow::Result<Option<String>>>;

    /// Quality checks before publish (spec v1.2) of the pages of
    /// `drafts[i]` for each `(i, rules)` in `check`: each rendered as the
    /// public would see it (no session), its internal links resolved
    /// against the site. With `key` (a release, named as for
    /// [`render_site`](Self::render_site)) the site is the whole site with
    /// every draft shown as published, so links between the drafts count;
    /// without, the published site, where only the draft's own page is
    /// added. `None` for an item whose type has no page.
    fn quality<'a>(
        &'a self,
        key: Option<String>,
        drafts: Vec<Item>,
        check: Vec<(usize, Rules)>,
    ) -> BoxFuture<'a, anyhow::Result<Vec<Option<Report>>>>;
}

/// The renderer, set once the server has one: the job worker's due
/// releases are checked through it. A process without one (`engine jobs
/// work`) leaves due releases to a server's worker.
pub type Slot = std::sync::Arc<std::sync::OnceLock<std::sync::Arc<dyn Preview>>>;
