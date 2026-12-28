//! The site's model lifecycle, put together where a database pool is made
//! for it (`engine serve`, every command that connects, the test client):
//! the site crate's validators, hooks and models (`App::validate`,
//! `App::before`, `App::model`...), plus the sinks of the site's
//! configuration (outbound webhooks, `[[webhooks]]`), attached to the pool
//! so every store made from it runs them (`engine_lifecycle::attach`).

use std::path::Path;

use anyhow::Result;
use engine_core::config::SiteConfig;
use engine_db::Db;

/// Attach the lifecycle for `site` to `db` (once per pool; a second call
/// changes nothing).
#[allow(unused_variables)]
pub(crate) fn attach(site: &Path, cfg: &SiteConfig, db: &Db) -> Result<()> {
    if db.attached().is_some() {
        return Ok(());
    }
    #[allow(unused_mut)]
    let mut life = crate::app::registry().server.lifecycle.clone();
    #[cfg(feature = "content")]
    {
        let reg = engine_content::Registry::load(site)?;
        let types: Vec<&str> = reg.types().map(|t| t.name.as_str()).collect();
        engine_lifecycle::model::check_models(&life, &types).map_err(anyhow::Error::msg)?;
        // A published item whose slug changes keeps its old address: a
        // redirect, in the save's own transaction (the contrib set).
        let routes = engine_content::redirects::item_routes(cfg);
        if !routes.is_empty() {
            life.sink(engine_content::redirects::slug_sink(routes));
        }
        // Which items use which file of the media library.
        #[cfg(feature = "media")]
        {
            let layout = std::sync::Arc::new(crate::media::layout(&reg, cfg));
            let drafts = layout.clone();
            life.draft_sink(std::sync::Arc::new(move |tx, ch| {
                let layout = drafts.clone();
                Box::pin(async move {
                    let (ty, id) = (ch.object_type, ch.object_id);
                    engine_media::usage::record(&layout, tx, ty, id, true, ch.before, ch.after)
                        .await
                })
            }));
            life.sink(std::sync::Arc::new(move |tx, ev| {
                let layout = layout.clone();
                Box::pin(async move {
                    match (ev.source, ev.object_id.parse()) {
                        ("content", Ok(id)) => {
                            engine_media::usage::record(
                                &layout,
                                tx,
                                &ev.object_type,
                                id,
                                false,
                                ev.before.as_ref(),
                                ev.after.as_ref(),
                            )
                            .await
                        }
                        _ => Ok(()),
                    }
                })
            }));
        }
    }
    #[cfg(not(feature = "content"))]
    engine_lifecycle::model::check_models(&life, &[]).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "jobs")]
    if let Some(w) = engine_webhooks::Webhooks::from_config(&cfg.webhooks)? {
        life.sink(engine_webhooks::sink(w));
    }
    audit_config(cfg)?;
    engine_lifecycle::attach(db, life);
    Ok(())
}

/// `[audit]`, checked.
pub(crate) fn audit_config(cfg: &SiteConfig) -> Result<engine_lifecycle::audit::AuditConfig> {
    engine_lifecycle::audit::AuditConfig::from_site(cfg.audit.as_ref())
}
