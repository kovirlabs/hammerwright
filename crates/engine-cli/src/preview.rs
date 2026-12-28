//! Draft previews for the admin (`workflow`'s preview page, a release's
//! whole-site preview and the visual editor's live preview): drafts
//! rendered by the site's own templates, as `request` renders that are
//! never cached for the public or written.

use axum::http::HeaderMap;
use engine_admin::preview::BoxFuture;
use engine_content::ContentSite;
use engine_content::quality::{self, Report, Rules};
use engine_content::redirects::Redirects;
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
            let cached = self.kept(&key);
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
            self.keep(key, overlay);
            Ok(html)
        })
    }

    fn quality<'a>(
        &'a self,
        key: Option<String>,
        drafts: Vec<Item>,
        check: Vec<(usize, Rules)>,
    ) -> BoxFuture<'a, anyhow::Result<Vec<Option<Report>>>> {
        Box::pin(async move {
            let r = (self.rm.current)();
            let cached = key.as_deref().and_then(|k| self.kept(k));
            let content = self.content.clone();
            let public_url = self.public_url.clone();
            let whole = key.is_some();
            let redirects = Redirects::new(self.content.store().db().clone());
            let rt = tokio::runtime::Handle::current();
            let (overlay, reports) = tokio::task::spawn_blocking(move || {
                let overlay = match (cached, whole) {
                    (Some(o), _) => Some(o),
                    (None, true) => Some(Arc::new(content.overlay(&drafts)?)),
                    (None, false) => None,
                };
                let run = || -> anyhow::Result<Vec<Option<Report>>> {
                    let mut out = Vec::with_capacity(check.len());
                    for (i, rules) in &check {
                        let Some(item) = drafts.get(*i) else {
                            out.push(None);
                            continue;
                        };
                        let Some((index, page)) = content.preview_page(r.config(), item) else {
                            out.push(None);
                            continue;
                        };
                        let base = page.path.clone();
                        // The page as an anonymous visitor gets it.
                        let ctx = context! {
                            user => RequestMode::user_value(None),
                            request => context! { path => base.clone(), query => (), args => context! {} },
                            preview => true,
                        };
                        let html = r.render_dynamic(index, page, &ctx)?.0;
                        let scan = quality::scan(&html);
                        // A path without a page may still have a redirect
                        // (asked only then). A database error is an error,
                        // not a broken link.
                        let mut failed = None;
                        let report = quality::check(&scan, &base, &public_url, rules, |p| {
                            matches!(r.resolve_path(p), Ok(Some(_)))
                                || rt.block_on(redirects.leads_on(p)).unwrap_or_else(|e| {
                                    failed = Some(e);
                                    true
                                })
                        });
                        if let Some(e) = failed {
                            return Err(e);
                        }
                        out.push(Some(report));
                    }
                    Ok(out)
                };
                let reports = match &overlay {
                    Some(o) => content.with_overlay(o, run)?,
                    None => run()?,
                };
                anyhow::Ok((overlay, reports))
            })
            .await??;
            if let (Some(k), Some(o)) = (key, overlay) {
                self.keep(k, o);
            }
            Ok(reports)
        })
    }
}

impl Preview {
    /// A whole-site preview's content kept for `key`.
    fn kept(&self, key: &str) -> Option<Arc<Overlay>> {
        let kept = self.overlays.lock().unwrap_or_else(|p| p.into_inner());
        kept.iter().find(|(k, _)| k == key).map(|(_, o)| o.clone())
    }

    fn keep(&self, key: String, overlay: Arc<Overlay>) {
        let mut kept = self.overlays.lock().unwrap_or_else(|p| p.into_inner());
        if !kept.iter().any(|(k, _)| *k == key) {
            kept.insert(0, (key, overlay));
            kept.truncate(OVERLAYS_KEPT);
        }
    }
}
