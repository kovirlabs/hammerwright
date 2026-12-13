//! The Site maintenance page's jobs (D039): the admin queues them
//! (`engine_admin::maintenance`, with its guards); this process runs them,
//! as low-priority background work (the `jobs` compartment, which shedding
//! refuses first). Each is idempotent: running one twice leaves the site as
//! running it once does.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use engine_admin::maintenance::kind;
use engine_core::tags::CacheTag;
use engine_jobs::{Handlers, JobContext};
use engine_publish::{PublishReport, Publisher};

/// Register the maintenance jobs for this server's publisher.
pub(crate) fn register(
    h: &mut Handlers,
    publisher: Arc<Publisher>,
    #[cfg(feature = "search")] search: Option<engine_search::SearchIndex>,
) {
    let p = publisher.clone();
    h.register(kind::RERENDER_ALL, move |_ctx| {
        let p = p.clone();
        async move { finish(blocking(move || p.rebuild_all()).await?) }
    });
    let p = publisher.clone();
    h.register(kind::RERENDER_TAGS, move |ctx| {
        let p = p.clone();
        async move {
            let tags = tags_of(&ctx)?;
            finish(blocking(move || p.rebuild_tags(&tags)).await?)
        }
    });
    let p = publisher.clone();
    h.register(kind::REPAIR, move |_ctx| {
        let p = p.clone();
        async move {
            let v = blocking(move || p.verify(true)).await?;
            println!("{}", v.summary());
            if !v.report.errors.is_empty() {
                bail!("{}", v.summary());
            }
            Ok(())
        }
    });
    let p = publisher.clone();
    h.register(kind::REINDEX, move |_ctx| {
        let p = p.clone();
        #[cfg(feature = "search")]
        let search = search.clone();
        async move {
            #[cfg(feature = "search")]
            if let Some(s) = &search {
                let n = s
                    .reindex_all()
                    .await
                    .context("rebuilding the search index")?;
                println!("search: {n} document(s) indexed");
            }
            finish(blocking(move || p.rebuild_index()).await?)
        }
    });
    let p = publisher;
    h.register(kind::CLEAR_CACHES, move |_ctx| {
        p.clear_caches();
        async { Ok(()) }
    });
}

/// The publisher blocks (it renders and writes files): off the runtime's
/// threads, in the job's compartment.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(engine_core::compartments::carry(f))
        .await
        .context("the maintenance job stopped")?
}

/// Pages that failed keep their old files; the job fails so its record
/// says so (and, after its last attempt, the administrators are alerted).
fn finish(r: PublishReport) -> Result<()> {
    println!("{}", r.summary());
    if !r.errors.is_empty() {
        bail!(
            "{} page(s) failed to render: {}",
            r.errors.len(),
            r.errors.join("; ")
        );
    }
    Ok(())
}

fn tags_of(ctx: &JobContext) -> Result<Vec<CacheTag>> {
    let tags = ctx
        .payload
        .get("tags")
        .and_then(|t| t.as_array())
        .context("the job has no tags")?;
    tags.iter()
        .map(|t| {
            t.as_str()
                .context("a tag is not text")?
                .parse::<CacheTag>()
                .map_err(anyhow::Error::from)
        })
        .collect()
}
