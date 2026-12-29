//! Database resilience (DECISIONS.md, "Database resilience"): a primary
//! with one streaming replica, each in a throwaway container of its own.
//! `engine serve` gets the multi-host URL
//! (`target_session_attrs=read-write`) and the replica in
//! `ENGINE_DATABASE_REPLICA_URLS`. A signed-out visitor's page is read from
//! the replica (with its replay paused it shows the older title while the
//! primary has the newer one); the lag guard leaves the replica out once it
//! is further behind than the limit; after the primary is stopped and the
//! replica promoted, the same process keeps serving, takes the publish lock
//! on the new primary and publishes an edit. The accounts are in a second
//! database on the same pair and come back with it.
//!
//! Needs `docker`, the `postgres:17` image and `--all-features`; runs under
//! scripts/test-postgres.sh (ENGINE_TEST_DATABASE_URL set), skipped
//! otherwise. Its containers and network (`wrought-test-failover-*`) are
//! removed at the end, also when it fails.

#![cfg(all(
    feature = "realtime",
    feature = "publish",
    feature = "jobs",
    feature = "admin"
))]

mod common;

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use common::*;

const IMAGE: &str = "postgres:17";

/// The containers and network of one run; removed on drop.
struct Pair {
    net: String,
    primary: String,
    replica: String,
}

impl Drop for Pair {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", "-v", &self.primary, &self.replica]);
        let _ = docker(&["network", "rm", &self.net]);
    }
}

fn docker(args: &[&str]) -> Result<String, String> {
    let out = Command::new("docker")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "docker {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn psql(container: &str, sql: &str) -> Result<String, String> {
    docker(&[
        "exec", container, "psql", "-U", "postgres", "-tAX", "-c", sql,
    ])
}

fn port(container: &str) -> u16 {
    let p = docker(&["port", container, "5432/tcp"]).unwrap();
    p.lines()
        .next()
        .and_then(|l| l.rsplit(':').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no port for {container}: {p}"))
}

fn wait(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < limit {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    panic!("timed out after {limit:?} waiting for {what}");
}

/// A primary and a streaming replica of it (`pg_basebackup -R`).
fn start_pair() -> Pair {
    let id = std::process::id();
    let pair = Pair {
        net: format!("wrought-test-failover-{id}"),
        primary: format!("wrought-test-failover-pg1-{id}"),
        replica: format!("wrought-test-failover-pg2-{id}"),
    };
    docker(&["network", "create", &pair.net]).unwrap();
    docker(&[
        "run",
        "-d",
        "--name",
        &pair.primary,
        "--network",
        &pair.net,
        "-p",
        "127.0.0.1::5432",
        "-e",
        "POSTGRES_HOST_AUTH_METHOD=trust",
        IMAGE,
        "-c",
        "wal_level=replica",
        "-c",
        "max_wal_senders=4",
        "-c",
        "fsync=off",
    ])
    .unwrap();
    // The image's initdb step runs a temporary server first (Unix socket
    // only); the real one starts after "init process complete".
    wait("the primary to start", Duration::from_secs(60), || {
        Command::new("docker")
            .args(["logs", &pair.primary])
            .output()
            .is_ok_and(|o| {
                String::from_utf8_lossy(&o.stdout).contains("init process complete")
                    || String::from_utf8_lossy(&o.stderr).contains("init process complete")
            })
            && psql(&pair.primary, "SELECT 1").is_ok_and(|o| o == "1")
    });
    docker(&[
        "exec",
        &pair.primary,
        "sh",
        "-c",
        "echo 'host replication all all trust' >> \"$PGDATA/pg_hba.conf\"",
    ])
    .unwrap();
    psql(&pair.primary, "SELECT pg_reload_conf()").unwrap();
    let script = format!(
        "until pg_basebackup -h {} -U postgres -D /tmp/standby -R -X stream -c fast; do \
         rm -rf /tmp/standby; sleep 1; done; chmod 700 /tmp/standby; \
         exec postgres -D /tmp/standby -c hot_standby=on -c fsync=off",
        pair.primary
    );
    docker(&[
        "run",
        "-d",
        "--name",
        &pair.replica,
        "--network",
        &pair.net,
        "-p",
        "127.0.0.1::5432",
        "--user",
        "postgres",
        "--entrypoint",
        "sh",
        IMAGE,
        "-c",
        &script,
    ])
    .unwrap();
    wait("the replica to stream", Duration::from_secs(60), || {
        psql(&pair.replica, "SELECT pg_is_in_recovery()").is_ok_and(|o| o == "t")
    });
    pair
}

fn set_title(db: &str, users: &[(&str, &str)], s: &str, title: &str) {
    engine_env(
        db,
        &[
            "content",
            "set",
            "--publish",
            "article",
            "1",
            "--site",
            s,
            "--set",
            &format!("title={title}"),
        ],
        None,
        users,
    );
}

/// A `request` page that queries the articles on each request (the
/// `/articles/` listing comes from the in-memory index, not a query).
const LATEST: &str = r#"{% extends "base.html" %}
{% block main %}<ul id="latest">{% for a in list_items("article", limit=50) %}<li>{{ a.title }}</li>{% endfor %}</ul>{% endblock %}"#;

/// That page, as a signed-out visitor.
fn list(port: u16, n: &mut u32) -> String {
    *n += 1;
    let r = Browser::new(port).get(&format!("/latest/?n={n}"));
    assert_eq!(r.status, 200, "{}", r.body);
    r.body
}

/// The health detail's `database.primary_reachable` and `primary_losses`
/// (this test calls from loopback). It is there while the status is 503.
fn primary(port: u16) -> (bool, u64) {
    let r = Browser::new(port).get("/_engine/health");
    let v: serde_json::Value = serde_json::from_str(&r.body).unwrap();
    let d = &v["database"];
    (
        d["primary_reachable"].as_bool().expect(&r.body),
        d["primary_losses"].as_u64().expect(&r.body),
    )
}

fn published(site: &Path, text: &str) -> bool {
    std::fs::read_to_string(site.join("public/articles/index.html")).is_ok_and(|p| p.contains(text))
}

#[test]
fn replica_reads_lag_guard_and_failover() {
    if std::env::var("ENGINE_TEST_DATABASE_URL").is_err()
        || docker(&["image", "inspect", IMAGE]).is_err()
    {
        eprintln!("skipped: needs scripts/test-postgres.sh and docker with {IMAGE}");
        return;
    }
    let pair = start_pair();
    let (p1, p2) = (port(&pair.primary), port(&pair.replica));
    let db = format!(
        "postgres://postgres@127.0.0.1:{p1},127.0.0.1:{p2}/postgres?target_session_attrs=read-write"
    );
    let replica = format!("postgres://postgres@127.0.0.1:{p2}/postgres");
    psql(&pair.primary, "CREATE DATABASE postgres_users").unwrap();
    let users = db.replace("/postgres?", "/postgres_users?");
    let users = [("ENGINE_DATABASE_USERS_URL", users.as_str())];

    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cms-site"),
        &site,
    );
    std::fs::write(site.join("templates/latest.html"), LATEST).unwrap();
    let toml = std::fs::read_to_string(site.join("site.toml")).unwrap();
    std::fs::write(
        site.join("site.toml"),
        format!(
            "{toml}\n[[routes]]\npath = \"/latest/\"\ntemplate = \"latest.html\"\n\
             mode = \"request\"\ntitle = \"Latest\"\n"
        ),
    )
    .unwrap();
    let s = site.to_str().unwrap();
    engine_env(&db, &["migrate", "--site", s], None, &users);
    engine_env(&db, &["content", "seed", "--site", s], None, &users);
    engine_env(&db, &["build", "--site", s], None, &users);

    let (srv, pa) = serve(
        &db,
        &site,
        &dir.path().join("serve.log"),
        &[
            users[0],
            ("ENGINE_DATABASE_REPLICA_URLS", replica.as_str()),
            ("ENGINE_DATABASE_REPLICA_MAX_LAG", "8"),
        ],
    );
    wait("the publish lock", Duration::from_secs(15), || {
        srv.log().contains("Publish lock taken")
    });
    let mut n = 0;

    // Reads come from the replica: with its replay paused, the page keeps
    // the title it had there while the primary has the new one.
    set_title(&db, &users, s, "Seen on both");
    wait(
        "the replica to replay the edit",
        Duration::from_secs(15),
        || list(pa, &mut n).contains("Seen on both"),
    );
    psql(&pair.replica, "SELECT pg_wal_replay_pause()").unwrap();
    let paused = Instant::now();
    set_title(&db, &users, s, "Only on the primary");
    let body = list(pa, &mut n);
    assert!(
        paused.elapsed() < Duration::from_secs(8),
        "too slow to test the replica read"
    );
    assert!(
        body.contains("Seen on both") && !body.contains("Only on the primary"),
        "a signed-out page is read from the replica while it is within the lag limit:\n{}\n{}",
        body.lines()
            .filter(|l| l.contains("<li>"))
            .take(3)
            .collect::<Vec<_>>()
            .join("\n"),
        srv.log()
    );
    // The primary has it (the leader published it from there).
    wait("the leader to publish", Duration::from_secs(15), || {
        published(&site, "Only on the primary")
    });

    // The lag guard: once it is further behind than the limit, its reads go
    // to the primary.
    wait(
        "the lag guard to leave the replica out",
        Duration::from_secs(20),
        || list(pa, &mut n).contains("Only on the primary"),
    );
    assert!(srv.log().contains("behind"), "{}", srv.log());
    psql(&pair.replica, "SELECT pg_wal_replay_resume()").unwrap();
    wait("the replica to catch up", Duration::from_secs(15), || {
        srv.log().contains("serves reads again")
    });

    // Failover: the primary goes away, the replica is promoted. The same
    // process keeps serving, takes the publish lock on the new primary and
    // publishes.
    let (reachable, losses) = primary(pa);
    assert!(reachable, "{}", srv.log());
    docker(&["kill", &pair.primary]).unwrap();
    // Before the promotion no host takes writes. The publish lock's session
    // notices within a heartbeat and its check (2 s + 3 s) with no request
    // asking for the database; the rest is room for a busy machine.
    wait(
        "the primary to be seen as lost",
        Duration::from_secs(30),
        || !primary(pa).0,
    );
    // Readiness is another question: the published copy still answers.
    let r = Browser::new(pa).get("/_engine/ready");
    assert_eq!((r.status, r.body.as_str()), (200, "ready\n"));
    assert!(!primary(pa).0, "a standby is not a primary");
    psql(&pair.replica, "SELECT pg_promote()").unwrap();
    wait(
        "the replica to take writes",
        Duration::from_secs(30),
        || psql(&pair.replica, "SELECT pg_is_in_recovery()").is_ok_and(|o| o == "f"),
    );
    wait(
        "the new primary to be reached",
        Duration::from_secs(30),
        || primary(pa).0,
    );
    assert!(primary(pa).1 > losses, "the outage is counted");
    wait("pages after the failover", Duration::from_secs(30), || {
        Browser::new(pa)
            .get(&format!("/latest/?failover={}", {
                n += 1;
                n
            }))
            .status
            == 200
    });
    wait(
        "the lock on the new primary",
        Duration::from_secs(30),
        || srv.log().matches("Publish lock taken").count() >= 2,
    );
    set_title(&db, &users, s, "Published after failover");
    wait(
        "a publish on the new primary",
        Duration::from_secs(30),
        || published(&site, "Published after failover"),
    );
    assert!(srv.log().contains("the primary is now"), "{}", srv.log());
    // The accounts too: this challenge is a write to the users database.
    wait(
        "sign-in after the failover",
        Duration::from_secs(30),
        || {
            let mut b = Browser::new(pa);
            let page = b.get("/account/login/");
            page.status == 200 && {
                let form = [
                    ("_csrf", &*hidden(&page.body, "_csrf")),
                    ("purpose", "login"),
                ];
                b.post("/account/passkey/options/", &form).status == 200
            }
        },
    );
    let r = Browser::new(pa).get("/_engine/ready");
    assert_eq!((r.status, r.body.as_str()), (200, "ready\n"));
    drop(srv);
    drop(pair);
}
