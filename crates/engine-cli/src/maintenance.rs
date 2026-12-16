//! The Site maintenance page's jobs (D039): the admin queues them
//! (`engine_admin::maintenance`, with its guards); this process runs them,
//! as low-priority background work (the `jobs` compartment, which shedding
//! refuses first). Each is idempotent: running one twice leaves the site as
//! running it once does. A run that succeeds records its counts
//! (`Jobs::once_summary`), which the page shows.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use engine_admin::maintenance::kind;
use engine_core::tags::CacheTag;
use engine_jobs::{Handlers, JobContext, Jobs};
use engine_publish::{PublishReport, Publisher};
use serde_json::{Map, Value, json};

/// The site's CDN purger and its `[cache.cdn]` settings (the keys of a
/// tag), for the purge by tag.
pub(crate) type Cdn = (engine_cdn::Purge, engine_core::cdn::CdnConfig);

/// Register the maintenance jobs for this server's publisher.
pub(crate) fn register(
    h: &mut Handlers,
    jobs: Jobs,
    publisher: Arc<Publisher>,
    cdn: Option<Cdn>,
    #[cfg(feature = "search")] search: Option<engine_search::SearchIndex>,
) {
    let (p, j) = (publisher.clone(), jobs.clone());
    h.register(kind::RERENDER_ALL, move |ctx| {
        let (p, j) = (p.clone(), j.clone());
        async move {
            let r = blocking(move || p.rebuild_all()).await?;
            done(&j, &ctx, finish(&r, Map::new())?).await
        }
    });
    let (p, j) = (publisher.clone(), jobs.clone());
    h.register(kind::RERENDER_TAGS, move |ctx| {
        let (p, j) = (p.clone(), j.clone());
        async move {
            let tags = tags_of(&ctx)?;
            let r = blocking(move || p.rebuild_tags(&tags)).await?;
            done(&j, &ctx, finish(&r, Map::new())?).await
        }
    });
    let (p, j) = (publisher.clone(), jobs.clone());
    h.register(kind::REPAIR, move |ctx| {
        let (p, j) = (p.clone(), j.clone());
        async move {
            let v = blocking(move || p.verify(true)).await?;
            println!("{}", v.summary());
            if !v.report.errors.is_empty() {
                bail!("{}", v.summary());
            }
            let found = v.missing.len() + v.damaged.len();
            done(
                &j,
                &ctx,
                counts([
                    ("checked", v.checked as i64),
                    ("repaired", found as i64),
                    ("unknown", v.unknown as i64),
                ]),
            )
            .await
        }
    });
    let (p, j) = (publisher.clone(), jobs.clone());
    h.register(kind::REINDEX, move |ctx| {
        let (p, j) = (p.clone(), j.clone());
        #[cfg(feature = "search")]
        let search = search.clone();
        async move {
            #[allow(unused_mut)]
            let mut sum = Map::new();
            #[cfg(feature = "search")]
            if let Some(s) = &search {
                let n = s
                    .reindex_all()
                    .await
                    .context("rebuilding the search index")?;
                println!("search: {n} document(s) indexed");
                sum.insert("indexed".into(), json!(n));
            }
            let r = blocking(move || p.rebuild_index()).await?;
            done(&j, &ctx, finish(&r, sum)?).await
        }
    });
    let (p, j) = (publisher, jobs.clone());
    h.register(kind::CLEAR_CACHES, move |ctx| {
        p.clear_caches();
        let j = j.clone();
        async move { done(&j, &ctx, Map::new()).await }
    });
    let j = jobs.clone();
    h.register(kind::RETRY_DEAD, move |ctx| {
        let j = j.clone();
        async move {
            let n = retry_dead(&j, &ctx).await?;
            done(&j, &ctx, counts([("retried", n as i64)])).await
        }
    });
    if let Some(cdn) = cdn {
        let j = jobs;
        h.register(kind::CDN_PURGE, move |ctx| {
            let (j, (purge, cfg)) = (j.clone(), cdn.clone());
            async move {
                let tags: Vec<String> = tags_of(&ctx)?.iter().map(|t| t.to_string()).collect();
                let all = format!("{}{}", cfg.key_prefix, engine_core::cdn::ALL);
                // Each tag's key, its collection's and the shortened lists'
                // (never the whole site: at most 20 tags).
                let keys = cfg.purge_keys(&tags, false);
                purge.keys(keys, Some(&all)).await?;
                println!("cdn: purged {} tag(s)", tags.len());
                done(&j, &ctx, counts([("purged", tags.len() as i64)])).await
            }
        });
    }
}

/// "Retry all dead jobs of this kind": the dead jobs of the kind the
/// administrator confirmed, up to the newest they saw (a job that died
/// since is not theirs to retry). A dead webhook delivery job's delivery
/// is opened again first, or the job would skip it.
async fn retry_dead(jobs: &Jobs, ctx: &JobContext) -> Result<u64> {
    let kind = ctx
        .payload
        .get("kind")
        .and_then(|k| k.as_str())
        .filter(|k| engine_admin::maintenance::retryable(k))
        .context("the job has no kind to retry")?;
    let newest = ctx
        .payload
        .get("newest")
        .and_then(|n| n.as_i64())
        .context("the job has no newest id")?;
    let ids = jobs.dead_ids(kind, newest).await?;
    if kind == engine_webhooks::KIND {
        engine_webhooks::reopen(jobs.db(), &ids).await?;
    }
    let n = jobs.retry_many(&ids).await?;
    println!("jobs: {n} dead `{kind}` job(s) queued again");
    Ok(n)
}

fn counts<const N: usize>(c: [(&str, i64); N]) -> Map<String, Value> {
    c.into_iter()
        .map(|(k, n)| (k.to_string(), json!(n)))
        .collect()
}

/// Record the run's counts for the page. The work is done: a failure here
/// is logged, never a reason to run it again.
async fn done(jobs: &Jobs, ctx: &JobContext, sum: Map<String, Value>) -> Result<()> {
    if let Err(e) = jobs.once_summary(&ctx.kind, Value::Object(sum)).await {
        engine_core::log::warn(&format!("{}: recording its summary: {e:#}", ctx.kind));
    }
    Ok(())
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
/// Else `sum` with the report's counts.
fn finish(r: &PublishReport, mut sum: Map<String, Value>) -> Result<Map<String, Value>> {
    println!("{}", r.summary());
    if !r.errors.is_empty() {
        bail!(
            "{} page(s) failed to render: {}",
            r.errors.len(),
            r.errors.join("; ")
        );
    }
    sum.insert(
        "rendered".into(),
        json!(r.rendered.len() + r.unchanged.len()),
    );
    sum.insert("deleted".into(), json!(r.deleted.len()));
    Ok(sum)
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
