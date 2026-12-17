//! Drafts rendered by the site's own templates, for the `workflow`
//! feature's preview page, a release's whole-site preview and the visual
//! editor's live preview.

use std::future::Future;
use std::pin::Pin;

use axum::http::HeaderMap;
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
}
