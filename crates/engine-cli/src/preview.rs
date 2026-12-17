//! Draft previews for the admin (`workflow`'s preview page, a release's
//! whole-site preview and the visual editor's live preview): drafts
//! rendered by the site's own templates, as `request` renders that are
//! never cached for the public or written.

use axum::http::HeaderMap;
use engine_admin::preview::BoxFuture;
use engine_content::ContentSite;
use engine_content::render::Overlay;
use engine_content::store::Item;
use minijinja::context;
use std::sync::{Arc, Mutex};

use crate::request::RequestMode;

pub struct Preview {
    pub rm: RequestMode,
    pub content: ContentSite,
    pub public_url: String,
    /// The last few whole-site previews' content, by key: following links
    /// through a release's preview reads the site once, not per page.
    pub overlays: Mutex<Vec<(String, Arc<Overlay>)>>,
}

/// Whole-site previews kept in memory at once.
const OVERLAYS_KEPT: usize = 2;

impl engine_admin::preview::Preview for Preview {
    fn render<'a>(
        &'a self,
        item: &'a Item,
        headers: &'a HeaderMap,
        block_markers: bool,
    ) -> BoxFuture<'a, anyhow::Result<Option<String>>> {
        Box::pin(async move {
            let r = (self.rm.current)();
            let Some((index, page)) = self.content.preview_page(r.config(), item) else {
                return Ok(None);
            };
            let session = self.rm.session(headers).await;
            let path = page.path.clone();
            let ctx = context! {
                user => RequestMode::user_value(session.as_ref()),
                request => context! { path => path, query => (), args => context! {} },
                // Fragments are not cached in previews: a draft must
                // never end up in a fragment the public sees.
                preview => true,
                // The visual editor's frame: blocks wrapped in comments
                // naming their ids (see render_block).
                block_markers => block_markers,
            };
            let html = tokio::task::spawn_blocking(move || r.render_dynamic(index, page, &ctx))
                .await??
                .0;
            let _ = &self.public_url;
            Ok(Some(html))
        })
    }

    fn render_site<'a>(
        &'a self,
        key: String,
        drafts: Vec<Item>,
        path: &'a str,
        headers: &'a HeaderMap,
    ) -> BoxFuture<'a, anyhow::Result<Option<String>>> {
        Box::pin(async move {
            let r = (self.rm.current)();
            let session = self.rm.session(headers).await;
            let user = RequestMode::user_value(session.as_ref());
            let cached = {
                let kept = self.overlays.lock().unwrap_or_else(|p| p.into_inner());
                kept.iter().find(|(k, _)| *k == key).map(|(_, o)| o.clone())
            };
            let content = self.content.clone();
            let path = path.to_string();
            let (overlay, html) = tokio::task::spawn_blocking(move || {
                let overlay = match cached {
                    Some(o) => o,
                    None => Arc::new(content.overlay(&drafts)?),
                };
                let html = content.with_overlay(&overlay, || {
                    let Some(route) = r.resolve_path(&path)? else {
                        return anyhow::Ok(None);
                    };
                    let ctx = context! {
                        user => user,
                        request => context! { path => route.path.clone(), query => (), args => context! {} },
                        // Never a cached fragment: a draft must not reach
                        // one the public sees.
                        preview => true,
                    };
                    Ok(Some(r.render_with(&route, &ctx)?.0))
                })?;
                anyhow::Ok((overlay, html))
            })
            .await??;
            let mut kept = self.overlays.lock().unwrap_or_else(|p| p.into_inner());
            if !kept.iter().any(|(k, _)| *k == key) {
                kept.insert(0, (key, overlay));
                kept.truncate(OVERLAYS_KEPT);
            }
            Ok(html)
        })
    }
}
