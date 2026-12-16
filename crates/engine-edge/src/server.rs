//! The listener: a connection cap before anything is read, the HTTP/1
//! parser's head limits, then the pipeline and the proxy per request.

use std::convert::Infallible;
use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::cluster::{SharedStore, hash_keys};
use crate::config::Config;
use crate::counter::{CounterStore, MemoryStore};
use crate::net::{Net, Trust};
use crate::pipeline::{Head, Pipeline};
use crate::upstream::{Body, Upstreams, text};

/// Everything a running edge holds.
pub struct Edge {
    pub trust: Trust,
    rules: Vec<crate::config::Rule>,
    /// The counts shared with the cell's other doors, if any.
    pub shared: Option<Arc<SharedStore>>,
    pub pipeline: Pipeline,
    pub upstreams: Arc<Upstreams>,
    header_read_timeout: Duration,
}

impl Edge {
    /// The edge for a validated config, counting in memory.
    pub fn new(cfg: &Config) -> Result<Edge, String> {
        Edge::with_store(
            cfg,
            Arc::new(MemoryStore::new(cfg.listen.counters)),
            hash_keys(None),
        )
    }

    /// The edge counting with its peers ([`SharedStore::run`] must run
    /// alongside).
    pub fn clustered(cfg: &Config, shared: Arc<SharedStore>) -> Result<Edge, String> {
        let mut edge = Edge::with_store(cfg, shared.clone(), shared.hash_keys())?;
        edge.shared = Some(shared);
        Ok(edge)
    }

    /// The edge with another counter store.
    pub fn with_store(
        cfg: &Config,
        store: Arc<dyn CounterStore>,
        hash_keys: (u64, u64),
    ) -> Result<Edge, String> {
        cfg.validate()?;
        let trust = Trust {
            proxies: cfg
                .forwarded
                .trusted_proxies
                .iter()
                .map(|s| s.parse::<Net>())
                .collect::<Result<_, _>>()?,
            hops: cfg.forwarded.hops,
            ipv6_prefix: cfg.forwarded.ipv6_prefix,
        };
        let pipeline = Pipeline::build(&cfg.rules, &trust, store, hash_keys)?;
        Ok(Edge {
            trust,
            rules: cfg.rules.clone(),
            shared: None,
            pipeline,
            upstreams: Arc::new(Upstreams::new(&cfg.upstream)),
            header_read_timeout: Duration::from_millis(cfg.listen.header_read_timeout_ms),
        })
    }

    async fn handle(&self, req: Request<Incoming>, peer: IpAddr) -> Response<Body> {
        let client = self.trust.client(req.headers(), peer);
        let head = Head {
            method: req.method(),
            uri: req.uri(),
            headers: req.headers(),
            client,
            now: Instant::now(),
        };
        if let Err(r) = self.pipeline.run(&head) {
            let mut resp = text(r.status, r.status.canonical_reason().unwrap_or("refused"));
            if let Some(s) = r.retry_after {
                resp.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from(s));
            }
            return resp;
        }
        let max_body = self.pipeline.limits.map(|l| l.max_body_bytes);
        self.upstreams
            .proxy(req, client, self.trust.is_proxy(peer), max_body)
            .await
    }
}

/// Serves until `shutdown` resolves: the health checks run alongside, and
/// both stop with it (open connections finish on their own).
pub async fn serve(
    listener: TcpListener,
    edge: Arc<Edge>,
    shutdown: impl Future<Output = ()>,
) -> std::io::Result<()> {
    let health = tokio::spawn(edge.upstreams.clone().health_loop());
    let limits = edge.pipeline.limits;
    let slots = Arc::new(Semaphore::new(
        limits.map_or(Semaphore::MAX_PERMITS, |l| l.max_connections),
    ));
    tokio::pin!(shutdown);
    let result = loop {
        let (stream, peer) = tokio::select! {
            _ = &mut shutdown => break Ok(()),
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                // Out of file descriptors and the like: wait, don't spin.
                Err(e) if is_transient(&e) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                Err(e) => break Err(e),
            },
        };
        // Over the connection cap: closed before a byte is read.
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let _ = stream.set_nodelay(true);
        let edge = edge.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let mut b = http1::Builder::new();
            b.timer(TokioTimer::new())
                .header_read_timeout(edge.header_read_timeout)
                .keep_alive(true);
            if let Some(l) = limits {
                b.max_buf_size(l.max_header_bytes)
                    .max_headers(l.max_headers);
            }
            let peer = peer.ip();
            let svc = service_fn(move |req| {
                let edge = edge.clone();
                async move { Ok::<_, Infallible>(edge.handle(req, peer).await) }
            });
            let _ = b.serve_connection(TokioIo::new(stream), svc).await;
        });
    };
    health.abort();
    result
}

fn is_transient(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        e.kind(),
        ConnectionAborted | ConnectionReset | Interrupted | WouldBlock
    ) || e.raw_os_error().is_some_and(|c| c == 23 || c == 24) // ENFILE, EMFILE
}

/// Serves `/_edge/status` (JSON) on its own listener, which the config
/// keeps to loopback; every other path is 404. One request per connection.
pub async fn serve_status(
    listener: TcpListener,
    edge: Arc<Edge>,
    shutdown: impl Future<Output = ()>,
) -> std::io::Result<()> {
    tokio::pin!(shutdown);
    loop {
        let (stream, _) = tokio::select! {
            _ = &mut shutdown => return Ok(()),
            a = listener.accept() => match a {
                Ok(a) => a,
                Err(e) if is_transient(&e) => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                Err(e) => return Err(e),
            },
        };
        let edge = edge.clone();
        tokio::spawn(async move {
            let svc = service_fn(move |req: Request<Incoming>| {
                let edge = edge.clone();
                async move {
                    let res = if req.uri().path() == "/_edge/status" {
                        let body = crate::cluster::status(
                            edge.upstreams.status(),
                            &edge.rules,
                            edge.shared.as_deref(),
                            Instant::now(),
                        );
                        let mut r = text(hyper::StatusCode::OK, &body.to_string());
                        r.headers_mut().insert(
                            header::CONTENT_TYPE,
                            HeaderValue::from_static("application/json"),
                        );
                        r
                    } else {
                        text(hyper::StatusCode::NOT_FOUND, "not found")
                    };
                    Ok::<_, Infallible>(res)
                }
            });
            let _ = http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
}
