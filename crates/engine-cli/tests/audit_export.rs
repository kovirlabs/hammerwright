//! `[audit.export]` and `engine audit export` through the real `engine`
//! binary: the server's schedule pushes to a collector on this machine,
//! the health detail and the doctor show it, and the command resumes from
//! its cursor file. Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "content", feature = "jobs"))]

mod common;

use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use common::*;
use engine_db::testing::TestDb;

const SECRET: (&str, &str) = ("HAMMERWRIGHT_TEST_SIEM_SECRET", "collector-secret");

/// Wait for `f`, at most 60 s: a tick of the schedule (5 s), one delivery
/// that times out on a busy machine (10 s) with its backoff (30 s and a
/// fifth), and the health detail's cache (10 s).
fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let start = std::time::Instant::now();
    while !f() {
        assert!(
            start.elapsed().as_secs() < 60,
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A collector that keeps each request whole and answers 204.
fn collector() -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let s = seen.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let text = String::from_utf8_lossy(&got).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if body.len() >= len {
                        s.lock().unwrap().push(text);
                        break;
                    }
                }
                match c.read(&mut buf) {
                    Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            let _ = c.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
        }
    });
    (port, seen)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_pushes_and_the_command_exports() {
    let Some(t) = TestDb::create("audit_export_binary").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || scenario(&url))
        .await
        .unwrap();
    t.cleanup().await;
}

fn scenario(db: &str) {
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &site,
    );
    let s = site.to_str().unwrap();
    let (port, seen) = collector();
    let mut toml: toml::Table = read(&site.join("site.toml")).parse().unwrap();
    let section = format!(
        "[export]\nurl = 'http://127.0.0.1:{port}/in'\nsecret_env = '{}'\nevery = '5s'",
        SECRET.0
    );
    toml.insert("audit".into(), toml::Value::Table(section.parse().unwrap()));
    std::fs::write(site.join("site.toml"), toml.to_string()).unwrap();
    engine(db, &["migrate", "--site", s], None);
    engine(db, &["build", "--site", s], None);
    let flag = |name: &str| engine(db, &["flags", "on", name, "--site", s], None);
    flag("first");

    // The command, with its cursor file.
    let cursor = dir.path().join("cursor");
    let export = |format: &str| {
        let c = cursor.to_str().unwrap();
        engine(
            db,
            &[
                "audit",
                "export",
                "--site",
                s,
                "--type",
                "flag",
                "--format",
                format,
                "--cursor-file",
                c,
            ],
            None,
        )
    };
    let out = export("json");
    assert!(
        out.contains(r#"{"schema":"hammerwright.audit.v1","uid":""#),
        "{out}"
    );
    assert!(out.contains(r#""id":"first""#), "{out}");
    flag("second");
    let out = export("cef");
    assert!(out.contains("CEF:0|Hammerwright|"), "{out}");
    assert!(
        out.contains("cs3=second") && !out.contains("cs3=first"),
        "{out}"
    );

    let doctor = || engine(db, &["doctor", "--site", s], None);
    let out = doctor();
    assert!(out.contains("Audit log export ([audit.export])"), "{out}");
    assert!(out.contains("nothing delivered yet"), "{out}");

    // The server's schedule.
    let (server, http) = serve(db, &site, &dir.path().join("log"), &[SECRET]);
    eventually("the push", || {
        seen.lock()
            .unwrap()
            .iter()
            .any(|r| r.contains(r#""id":"second""#))
    });
    let first = seen.lock().unwrap()[0].to_ascii_lowercase();
    assert!(first.contains("hammerwright-signature: t="), "{first}");
    assert!(
        first.contains("hammerwright-event: audit.export"),
        "{first}"
    );
    let mut b = Browser::new(http);
    eventually("the health detail to say so", || {
        let h: serde_json::Value = serde_json::from_str(&b.get("/_engine/health").body).unwrap();
        h["audit_export"]["cursor"].as_i64() > Some(0) && h["audit_export"]["waiting"] == 0
    });
    let text = b.get("/_engine/health?format=text").body;
    assert!(
        text.contains("audit export: ") && text.contains("; last delivery"),
        "{text}"
    );
    let out = doctor();
    assert!(out.contains("; last delivery"), "{out}\n{}", server.log());
}
