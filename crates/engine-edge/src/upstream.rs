//! The engine nodes: round robin over the nodes that are healthy and not
//! ejected, active health checks on a path (readiness routes; liveness
//! tells a node that is up but not ready from one that is down), passive
//! ejection after failed requests, and the proxying itself.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Empty, LengthLimitError, Limited, combinators::BoxBody};
use hyper::body::Incoming;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;

use crate::config;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = BoxBody<Bytes, BoxError>;

pub struct Node {
    pub addr: SocketAddr,
    authority: HeaderValue,
    /// The last health check answered 2xx (true until the first check, so
    /// a fresh edge serves at once; passive ejection covers a dead node).
    healthy: AtomicBool,
    /// The last liveness probe answered 2xx. Asked only when the health
    /// check fails (a ready node is alive), so it costs nothing while the
    /// node is ready; it never routes, it names the node's state.
    alive: AtomicBool,
    /// Failed requests in a row.
    failures: AtomicU32,
    /// Milliseconds since [`Upstreams::base`] until which the node is
    /// ejected (0: not ejected).
    ejected_until: AtomicU64,
}

pub struct Upstreams {
    pub nodes: Vec<Node>,
    next: AtomicUsize,
    base: Instant,
    client: Client<HttpConnector, Body>,
    health_path: String,
    alive_path: String,
    health_interval: Duration,
    health_timeout: Duration,
    eject_after: u32,
    eject_for: Duration,
    response_timeout: Duration,
}

/// Request headers that belong to one connection, never forwarded.
const HOP: [HeaderName; 8] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

fn strip_hop_headers(h: &mut HeaderMap) {
    // Headers the Connection header names are hop-by-hop too.
    let named: Vec<HeaderName> = h
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|n| HeaderName::from_bytes(n.trim().as_bytes()).ok())
        .collect();
    for n in named.iter().chain(HOP.iter()) {
        h.remove(n);
    }
    h.remove("proxy-connection");
}

impl Upstreams {
    pub fn new(cfg: &config::Upstream) -> Upstreams {
        let mut conn = HttpConnector::new();
        conn.set_nodelay(true);
        conn.set_connect_timeout(Some(Duration::from_millis(cfg.connect_timeout_ms)));
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(60))
            .build(conn);
        Upstreams {
            nodes: cfg
                .nodes
                .iter()
                .map(|a| Node {
                    addr: *a,
                    authority: HeaderValue::from_str(&a.to_string())
                        .expect("a socket address is a header value"),
                    healthy: AtomicBool::new(true),
                    alive: AtomicBool::new(true),
                    failures: AtomicU32::new(0),
                    ejected_until: AtomicU64::new(0),
                })
                .collect(),
            next: AtomicUsize::new(0),
            base: Instant::now(),
            client,
            health_path: cfg.health_path.clone(),
            alive_path: cfg.alive_path.clone(),
            health_interval: Duration::from_millis(cfg.health_interval_ms),
            health_timeout: Duration::from_millis(cfg.health_timeout_ms),
            eject_after: cfg.eject_after,
            eject_for: Duration::from_millis(cfg.eject_ms),
            response_timeout: Duration::from_millis(cfg.response_timeout_ms),
        }
    }

    fn now_ms(&self) -> u64 {
        self.base.elapsed().as_millis() as u64
    }

    /// Whether node `i` gets traffic now.
    pub fn usable(&self, i: usize) -> bool {
        let n = &self.nodes[i];
        n.healthy.load(Ordering::Relaxed)
            && n.ejected_until.load(Ordering::Relaxed) <= self.now_ms()
    }

    pub fn healthy(&self, i: usize) -> bool {
        self.nodes[i].healthy.load(Ordering::Relaxed)
    }

    pub fn ejected(&self, i: usize) -> bool {
        self.nodes[i].ejected_until.load(Ordering::Relaxed) > self.now_ms()
    }

    /// Node `i`'s state from the last checks: `ready` (gets traffic unless
    /// ejected), `alive, not ready` (draining, schema behind, database
    /// unreachable: no traffic, but the process answers) or `down`.
    pub fn state(&self, i: usize) -> &'static str {
        let n = &self.nodes[i];
        if n.healthy.load(Ordering::Relaxed) {
            "ready"
        } else if n.alive.load(Ordering::Relaxed) {
            "alive, not ready"
        } else {
            "down"
        }
    }

    /// The `upstream` part of `/_edge/status`: each node's state.
    pub fn status(&self) -> serde_json::Value {
        let nodes: Vec<serde_json::Value> = (0..self.nodes.len())
            .map(|i| {
                serde_json::json!({
                    "node": self.nodes[i].addr.to_string(),
                    "state": self.state(i),
                    "ejected": self.ejected(i),
                })
            })
            .collect();
        serde_json::Value::Array(nodes)
    }

    /// The next usable node in turn, skipping `tried`.
    fn pick(&self, tried: &[usize]) -> Option<usize> {
        let n = self.nodes.len();
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        (0..n)
            .map(|k| (start + k) % n)
            .find(|i| !tried.contains(i) && self.usable(*i))
    }

    fn report(&self, i: usize, ok: bool) {
        let n = &self.nodes[i];
        if ok {
            n.failures.store(0, Ordering::Relaxed);
            return;
        }
        let f = n.failures.fetch_add(1, Ordering::Relaxed) + 1;
        if f >= self.eject_after {
            n.failures.store(0, Ordering::Relaxed);
            let until = self.now_ms() + self.eject_for.as_millis() as u64;
            n.ejected_until.store(until.max(1), Ordering::Relaxed);
            eprintln!("edge: node {} ejected after {f} failures", n.addr);
        }
    }

    /// Polls every node's health path, forever (spawned by the server).
    pub async fn health_loop(self: Arc<Self>) {
        let mut tick = tokio::time::interval(self.health_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let checks = (0..self.nodes.len()).map(|i| {
                let me = self.clone();
                async move { (i, me.check(i).await) }
            });
            for (i, (ready, alive)) in futures_join(checks).await {
                let n = &self.nodes[i];
                let was = self.state(i);
                n.alive.store(alive, Ordering::Relaxed);
                n.healthy.store(ready, Ordering::Relaxed);
                let now = self.state(i);
                if was != now {
                    eprintln!("edge: node {} {now}", n.addr);
                }
            }
        }
    }

    /// (ready, alive): the health path, and only when it fails the
    /// liveness path.
    async fn check(&self, i: usize) -> (bool, bool) {
        if self.probe(i, &self.health_path).await {
            return (true, true);
        }
        (false, self.probe(i, &self.alive_path).await)
    }

    async fn probe(&self, i: usize, path: &str) -> bool {
        let n = &self.nodes[i];
        let Ok(uri) = format!("http://{}{}", n.addr, path).parse::<Uri>() else {
            return false;
        };
        let mut req = Request::new(empty());
        *req.uri_mut() = uri;
        req.headers_mut().insert(header::HOST, n.authority.clone());
        match tokio::time::timeout(self.health_timeout, self.client.request(req)).await {
            Ok(Ok(resp)) => {
                let ok = resp.status().is_success();
                // Drain the small body so the connection goes back to the
                // pool.
                let _ = tokio::time::timeout(self.health_timeout, resp.into_body().collect()).await;
                ok
            }
            _ => false,
        }
    }

    /// Sends the request to a node and returns its response. Requests
    /// without a body (GET, HEAD, OPTIONS with no length) are tried once
    /// more on another node when the first cannot be reached.
    pub async fn proxy(
        &self,
        req: Request<Incoming>,
        client: Option<IpAddr>,
        from_trusted_proxy: bool,
        max_body: Option<u64>,
    ) -> Response<Body> {
        let (mut parts, body) = req.into_parts();
        strip_hop_headers(&mut parts.headers);
        // The engine's trust rule (`Trust::client`, one hop) reads the
        // rightmost entry: the edge sends exactly one, the client it named,
        // or none when the client is unknown (the engine then takes it as
        // unknown too, never as the edge).
        parts.headers.remove(X_FORWARDED_FOR);
        parts.headers.remove(header::FORWARDED);
        if let Some(client) = client {
            parts.headers.insert(
                X_FORWARDED_FOR,
                HeaderValue::from_str(&client.to_string()).expect("an address is a header value"),
            );
        }
        if !from_trusted_proxy || !parts.headers.contains_key(&X_FORWARDED_PROTO) {
            parts
                .headers
                .insert(X_FORWARDED_PROTO, HeaderValue::from_static("http"));
        }
        let path = parts
            .uri
            .path_and_query()
            .map_or("/", |p| p.as_str())
            .to_string();

        let bodiless = matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS)
            && !parts.headers.contains_key(header::TRANSFER_ENCODING)
            && parts
                .headers
                .get(header::CONTENT_LENGTH)
                .is_none_or(|v| v.as_bytes() == b"0");
        let mut body = Some(match max_body {
            Some(max) => Limited::new(body, max as usize).boxed(),
            None => body.map_err(|e| Box::new(e) as BoxError).boxed(),
        });

        let mut tried = Vec::with_capacity(2);
        let attempts = if bodiless { 2 } else { 1 };
        for _ in 0..attempts {
            let Some(i) = self.pick(&tried) else {
                break;
            };
            tried.push(i);
            let node = &self.nodes[i];
            let Ok(uri) = format!("http://{}{}", node.addr, path).parse::<Uri>() else {
                return status(StatusCode::BAD_REQUEST);
            };
            let b = if bodiless {
                empty()
            } else {
                body.take().unwrap_or_else(empty)
            };
            let mut up = Request::new(b);
            *up.method_mut() = parts.method.clone();
            *up.uri_mut() = uri;
            *up.headers_mut() = parts.headers.clone();
            match tokio::time::timeout(self.response_timeout, self.client.request(up)).await {
                Ok(Ok(resp)) => {
                    let gateway = matches!(resp.status().as_u16(), 502..=504);
                    self.report(i, !gateway);
                    let (mut rp, rb) = resp.into_parts();
                    strip_hop_headers(&mut rp.headers);
                    return Response::from_parts(
                        rp,
                        rb.map_err(|e| Box::new(e) as BoxError).boxed(),
                    );
                }
                Ok(Err(e)) => {
                    // Only what says the node is down counts toward its
                    // ejection: a client's oversized or broken body must
                    // not eject a healthy node.
                    if e.is_connect() {
                        self.report(i, false);
                        continue;
                    }
                    if too_long(&e) {
                        return status(StatusCode::PAYLOAD_TOO_LARGE);
                    }
                    return status(StatusCode::BAD_GATEWAY);
                }
                Err(_) => {
                    // A slow upload is the client's time, not the node's.
                    if bodiless {
                        self.report(i, false);
                    }
                    return status(StatusCode::GATEWAY_TIMEOUT);
                }
            }
        }
        if tried.is_empty() {
            status(StatusCode::SERVICE_UNAVAILABLE)
        } else {
            status(StatusCode::BAD_GATEWAY)
        }
    }
}

/// Whether the request failed because its body passed `max_body_bytes`
/// while streaming (no `Content-Length` to refuse it up front).
fn too_long(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur = Some(e);
    while let Some(err) = cur {
        if err.is::<LengthLimitError>() {
            return true;
        }
        cur = err.source();
    }
    false
}

/// Runs the futures together (the health checks of every node) without a
/// dependency on `futures`.
async fn futures_join<F, T>(futs: impl Iterator<Item = F>) -> Vec<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handles: Vec<_> = futs.map(tokio::spawn).collect();
    let mut out = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(v) = h.await {
            out.push(v);
        }
    }
    out
}

pub fn empty() -> Body {
    Empty::<Bytes>::new().map_err(|n| match n {}).boxed()
}

pub fn text(code: StatusCode, msg: &str) -> Response<Body> {
    let mut r = Response::new(
        http_body_util::Full::new(Bytes::copy_from_slice(msg.as_bytes()))
            .map_err(|n| match n {})
            .boxed(),
    );
    *r.status_mut() = code;
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn status(code: StatusCode) -> Response<Body> {
    text(code, code.canonical_reason().unwrap_or(""))
}
