//! Three edge doors in one process, sharing counts over loopback UDP: a
//! client spreading requests over all three meets about one global limit;
//! when a door dies, the others say so and a closed rule divides its limit.

use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use engine_edge::cluster::{SharedStore, read_key, status};
use engine_edge::counter::{CounterKey, CounterStore, Limit, Subject, Take};
use engine_edge::{Config, Edge, serve_status};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinHandle;

const KEY: &[u8] = b"a-shared-key-of-at-least-32-bytes-long";
/// Rule 0 (rate_ip, open) and rule 1 (rate_key, closed): 10/s, burst 30.
const OPEN: u16 = 0;
const CLOSED: u16 = 1;
const LIM: Limit = Limit {
    per_second: 10.0,
    burst: 30,
};

fn config(bind: SocketAddr, peers: &[SocketAddr]) -> Config {
    let peers = peers
        .iter()
        .map(|p| format!("\"{p}\""))
        .collect::<Vec<_>>()
        .join(", ");
    Config::parse(&format!(
        r#"
        [listen]
        addr = "127.0.0.1:0"
        [upstream]
        nodes = ["127.0.0.1:1"]
        [cluster]
        bind = "{bind}"
        peers = [{peers}]
        key_file = "unused"
        interval_ms = 20
        peer_timeout_ms = 200
        [[rule]]
        kind = "rate_ip"
        fail = "open"
        per_second = 10
        burst = 30
        [[rule]]
        kind = "rate_key"
        fail = "closed"
        header = "x-api-key"
        per_second = 10
        burst = 30
        "#
    ))
    .unwrap()
}

struct Door {
    cfg: Config,
    store: Arc<SharedStore>,
    task: JoinHandle<()>,
}

async fn doors(n: usize) -> Vec<Door> {
    let mut socks = Vec::new();
    for _ in 0..n {
        socks.push(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    }
    let addrs: Vec<SocketAddr> = socks.iter().map(|s| s.local_addr().unwrap()).collect();
    socks
        .into_iter()
        .enumerate()
        .map(|(i, sock)| {
            let peers: Vec<_> = addrs.iter().copied().filter(|a| *a != addrs[i]).collect();
            let cfg = config(addrs[i], &peers);
            let store = Arc::new(SharedStore::new(&cfg, KEY.to_vec()).unwrap());
            let task = tokio::spawn({
                let store = store.clone();
                async move { store.run(sock).await }
            });
            Door { cfg, store, task }
        })
        .collect()
}

fn key(rule: u16, n: u8) -> CounterKey {
    CounterKey {
        rule,
        subject: Subject::Net(IpAddr::from([198, 51, 100, n])),
    }
}

async fn all_up(ds: &[Door]) {
    let until = Instant::now() + Duration::from_secs(3);
    while ds.iter().any(|d| d.store.lost(Instant::now()) > 0) {
        assert!(Instant::now() < until, "doors never heard each other");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_spread_over_three_doors_meets_one_limit() {
    let ds = doors(3).await;
    all_up(&ds).await;
    // One request a millisecond, in turn over the three doors, for 1.5 s.
    let start = Instant::now();
    let run = Duration::from_millis(1500);
    let (mut sent, mut allowed) = (0u32, 0u32);
    while start.elapsed() < run {
        let d = &ds[sent as usize % 3];
        if d.store.take(key(OPEN, 1), LIM, Instant::now()) == Ok(Take::Allowed) {
            allowed += 1;
        }
        sent += 1;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let secs = start.elapsed().as_secs_f64();
    let global = f64::from(LIM.burst) + LIM.per_second * secs;
    // Alone, each door would have let through `global`: three times as many.
    eprintln!("sent {sent}, allowed {allowed}, global limit {global:.0}");
    assert!(sent > 300, "the client kept sending ({sent})");
    assert!(
        f64::from(allowed) <= global * 1.25,
        "allowed {allowed} over a global limit of {global:.0}"
    );
    assert!(
        f64::from(allowed) >= global * 0.8,
        "allowed {allowed}, well under a global limit of {global:.0}"
    );
    for d in ds {
        d.task.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_door_divides_closed_rules_and_shows_in_status() {
    let ds = doors(3).await;
    all_up(&ds).await;
    let a = &ds[0];
    let edge = Arc::new(Edge::clustered(&a.cfg, a.store.clone()).unwrap());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let status_addr = l.local_addr().unwrap();
    let st = tokio::spawn(serve_status(l, edge, std::future::pending()));

    let body = get(status_addr, "/_edge/status").await;
    assert!(body.contains(r#""lost_peers":0"#), "{body}");
    assert!(body.contains(r#""mode":"shared""#), "{body}");

    // Kill the third door mid-run.
    ds[2].task.abort();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let now = Instant::now();
    assert_eq!(a.store.lost(now), 1);
    assert_eq!(ds[1].store.lost(now), 1);

    let v = status(serde_json::Value::Null, &a.cfg.rules, Some(&a.store), now);
    assert_eq!(v["rules"][0]["mode"], "open");
    assert_eq!(v["rules"][0]["burst"], 30);
    assert_eq!(v["rules"][1]["mode"], "divided");
    assert_eq!(v["rules"][1]["burst"], 10);
    let peers = v["cluster"]["peers"].as_array().unwrap();
    assert_eq!(peers[0]["up"], true);
    assert_eq!(peers[1]["up"], false);
    let body = get(status_addr, "/_edge/status").await;
    assert!(body.contains(r#""mode":"divided""#), "{body}");
    assert!(get(status_addr, "/").await.starts_with("HTTP/1.1 404"));

    // Closed: a third of the burst. Open: the whole burst, locally.
    let count = |rule, n| {
        (0..60)
            .filter(|_| a.store.take(key(rule, n), LIM, now) == Ok(Take::Allowed))
            .count()
    };
    assert_eq!(count(CLOSED, 2), 10);
    assert_eq!(count(OPEN, 3), 30);

    // The two left still share: b spends what a let through.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let b = &ds[1].store;
    let left = (0..60)
        .filter(|_| b.take(key(OPEN, 3), LIM, Instant::now()) == Ok(Take::Allowed))
        .count();
    assert!(
        left <= 3,
        "b let {left} more through after a spent the burst"
    );

    st.abort();
    for d in ds {
        d.task.abort();
    }
}

async fn get(addr: SocketAddr, path: &str) -> String {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(format!("GET {path} HTTP/1.1\r\nhost: x\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[test]
fn the_key_file_must_be_private_and_long_enough() {
    let dir = std::env::temp_dir().join(format!("hw-edge-key-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("cluster.key");
    std::fs::write(&f, "0123456789abcdef0123456789abcdef0123456789abcdef\n").unwrap();
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
    let e = read_key(&f).unwrap_err();
    assert!(e.contains("0600"), "{e}");
    std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(read_key(&f).unwrap().len(), 48);
    std::fs::write(&f, "short\n").unwrap();
    assert!(read_key(&f).unwrap_err().contains("at least 32"));
    std::fs::remove_dir_all(&dir).unwrap();
}
