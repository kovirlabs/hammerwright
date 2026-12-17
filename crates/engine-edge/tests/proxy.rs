//! The edge in front of two fake engine nodes: requests alternate, the
//! node's view of the client is the one the edge named, and when one node
//! dies every request still lands on the other; a node that is alive but
//! not ready gets no traffic and is told apart from a dead one.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use engine_edge::{Config, Edge, serve};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};

/// A fake engine node answering with its name and the X-Forwarded-For it
/// got. Aborting the handle closes the listener and every connection.
async fn node(name: &'static str) -> (SocketAddr, JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut conns = JoinSet::new();
        loop {
            let Ok((s, _)) = l.accept().await else { break };
            conns.spawn(async move {
                let svc = service_fn(move |req: Request<Incoming>| async move {
                    // "draining" stands in for an engine node that is up
                    // but not ready (D049): /_engine/ready 503, the rest 200.
                    if name == "draining" && req.uri().path() == "/_engine/ready" {
                        let mut r = Response::new(Full::new(Bytes::from("not ready")));
                        *r.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
                        return Ok::<_, Infallible>(r);
                    }
                    let xff = req
                        .headers()
                        .get("x-forwarded-for")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let body = req.into_body().collect().await.map(|b| b.to_bytes().len());
                    let mut r = Response::new(Full::new(Bytes::from(name)));
                    r.headers_mut().insert("x-seen-for", xff.parse().unwrap());
                    r.headers_mut()
                        .insert("x-body-len", body.unwrap_or(0).to_string().parse().unwrap());
                    Ok::<_, Infallible>(r)
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(s), svc)
                    .await;
            });
        }
    });
    (addr, task)
}

type C = Client<HttpConnector, Full<Bytes>>;

async fn send(
    c: &C,
    edge: SocketAddr,
    method: &str,
    xff: Option<&str>,
    body: &str,
) -> (StatusCode, String, String, String) {
    let mut b = Request::builder()
        .method(method)
        .uri(format!("http://{edge}/page?x=1"));
    if let Some(x) = xff {
        b = b.header("x-forwarded-for", x);
    }
    let resp = c
        .request(b.body(Full::new(Bytes::from(body.to_string()))).unwrap())
        .await
        .unwrap();
    let st = resp.status();
    let h = |n: &str| {
        resp.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let (seen, len) = (h("x-seen-for"), h("x-body-len"));
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (st, String::from_utf8_lossy(&body).into_owned(), seen, len)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn round_robin_then_one_node_dies() {
    let (a, _a) = node("a").await;
    let (b, kill_b) = node("b").await;
    let cfg = Config::parse(&format!(
        "[listen]\naddr = \"127.0.0.1:0\"\n\
         [upstream]\nnodes = [\"{a}\", \"{b}\"]\nhealth_path = \"/ready\"\n\
         health_interval_ms = 100\nhealth_timeout_ms = 200\neject_after = 1\neject_ms = 60000\n\
         [[rule]]\nkind = \"limits\"\nfail = \"closed\"\nmax_body_bytes = 1000\n\
         [[rule]]\nkind = \"sanity\"\nfail = \"closed\"\n\
         [[rule]]\nkind = \"rate_ip\"\nfail = \"open\"\nper_second = 1000\nburst = 1000\n"
    ))
    .unwrap();
    let edge = Arc::new(Edge::new(&cfg).unwrap());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(l, edge.clone(), async {
        let _ = stopped.await;
    }));
    let c: C = Client::builder(TokioExecutor::new()).build_http();

    // Both nodes serve, in turn.
    let mut seen = Vec::new();
    for _ in 0..10 {
        let (st, who, _, _) = send(&c, at, "GET", None, "").await;
        assert_eq!(st, 200);
        seen.push(who);
    }
    let count = |n: &str| seen.iter().filter(|s| *s == n).count();
    assert_eq!((count("a"), count("b")), (5, 5), "{seen:?}");

    // The node sees the client the edge named, never what the client wrote.
    let (_, _, xff, _) = send(&c, at, "GET", Some("6.6.6.6"), "").await;
    assert_eq!(xff, "127.0.0.1");
    // Bodies pass; an oversized one is refused at the edge.
    let (st, _, _, len) = send(&c, at, "POST", None, "hello").await;
    assert_eq!((st.as_u16(), len.as_str()), (200, "5"));
    let (st, _, _, _) = send(&c, at, "POST", None, &"x".repeat(2000)).await;
    assert_eq!(st, 413);

    // A chunked body over the limit (no Content-Length to refuse up front)
    // is cut off while it streams: 413, and no node is ejected for it.
    let chunked = Request::post(format!("http://{at}/page"))
        .body(Chunked(Some(Bytes::from("y".repeat(2000)))))
        .unwrap();
    let raw: Client<HttpConnector, _> = Client::builder(TokioExecutor::new()).build_http();
    let resp = raw.request(chunked).await.unwrap();
    assert_eq!(resp.status(), 413);
    assert!(!edge.upstreams.ejected(0) && !edge.upstreams.ejected(1));

    // Node b dies. Every request still succeeds, on a.
    kill_b.abort();
    let _ = kill_b.await;
    for i in 0..20 {
        let (st, who, _, _) = send(&c, at, "GET", None, "").await;
        assert_eq!((st.as_u16(), who.as_str()), (200, "a"), "request {i}");
    }
    // A POST (never retried) also lands on a now: b is ejected.
    let (st, who, _, _) = send(&c, at, "POST", None, "x").await;
    assert_eq!((st.as_u16(), who.as_str()), (200, "a"));
    assert!(edge.upstreams.ejected(1), "b ejected after its failure");
    // The health check marks it down too.
    let mut down = false;
    for _ in 0..30 {
        if !edge.upstreams.healthy(1) {
            down = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(down, "health check marks the dead node unhealthy");
    assert!(edge.upstreams.healthy(0));

    let _ = stop.send(());
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn no_usable_node_is_a_503_and_rate_limits_hold() {
    // Port 1 on loopback refuses at once.
    let cfg = Config::parse(
        "[listen]\naddr = \"127.0.0.1:0\"\n\
         [upstream]\nnodes = [\"127.0.0.1:1\"]\neject_after = 1\neject_ms = 60000\n\
         [[rule]]\nkind = \"rate_ip\"\nfail = \"open\"\nper_second = 0.01\nburst = 3\n",
    )
    .unwrap();
    let edge = Arc::new(Edge::new(&cfg).unwrap());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(l, edge, async {
        let _ = stopped.await;
    }));
    let c: C = Client::builder(TokioExecutor::new()).build_http();
    let mut codes = Vec::new();
    for _ in 0..5 {
        codes.push(send(&c, at, "GET", None, "").await.0.as_u16());
    }
    // First: the node refuses (502) and is ejected; then none is usable
    // (503); then the rate limit (429).
    assert_eq!(codes, [502, 503, 503, 429, 429]);
    let _ = stop.send(());
    server.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routes_on_ready_and_names_alive_but_not_ready() {
    let (a, _a) = node("a").await;
    let (d, _d) = node("draining").await;
    // Default paths: /_engine/ready routes, /_engine/alive names the state.
    let cfg = Config::parse(&format!(
        "[listen]\naddr = \"127.0.0.1:0\"\n\
         [upstream]\nnodes = [\"{a}\", \"{d}\", \"127.0.0.1:1\"]\n\
         health_interval_ms = 50\nhealth_timeout_ms = 200\n"
    ))
    .unwrap();
    let edge = Arc::new(Edge::new(&cfg).unwrap());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(l, edge.clone(), async {
        let _ = stopped.await;
    }));
    let up = &edge.upstreams;
    for _ in 0..100 {
        if up.state(1) != "ready" && up.state(2) == "down" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        [up.state(0), up.state(1), up.state(2)],
        ["ready", "alive, not ready", "down"]
    );
    let s = up.status();
    assert_eq!(s[1]["state"], "alive, not ready");
    // Only the ready node gets traffic.
    let c: C = Client::builder(TokioExecutor::new()).build_http();
    for _ in 0..6 {
        let (st, who, _, _) = send(&c, at, "GET", None, "").await;
        assert_eq!((st.as_u16(), who.as_str()), (200, "a"));
    }
    let _ = stop.send(());
    server.await.unwrap().unwrap();
}

/// A one-frame body that does not tell its length, so it goes out chunked.
struct Chunked(Option<Bytes>);

impl hyper::body::Body for Chunked {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, Infallible>>> {
        std::task::Poll::Ready(self.0.take().map(|b| Ok(hyper::body::Frame::data(b))))
    }
}
