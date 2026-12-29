//! `engine keys`, `engine doctor`'s lines on account fields and the sealing
//! at start, with the built binary: a site without a key gets one, changes
//! it, and a node with the wrong one is told.
//!
//! Needs ENGINE_TEST_DATABASE_URL (skipped otherwise).
#![cfg(feature = "app")]

mod common;
use common::*;

use std::process::Command;

use engine_db::testing::{TestDb, exec_sql, query_i64};

const SECOND: &str = "the second key of this site, not a secret 01";

#[tokio::test(flavor = "multi_thread")]
async fn a_site_gets_a_key_and_changes_it() {
    let Some(t) = TestDb::create("cli_keys").await else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let site = dir.path().join("site");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("site.toml"), "[site]\nname = \"Keys\"\n").unwrap();
    let at = site.to_str().unwrap();
    let run = |args: &[&str], env: &[(&str, &str)]| {
        let mut all = args.to_vec();
        all.extend(["--site", at]);
        engine_env(&t.url, &all, None, env)
    };
    let none = [("ENGINE_SECRET_KEY", "")];
    run(&["migrate"], &[]);
    exec_sql(
        t.users(),
        "INSERT INTO engine_users (email, password_hash) VALUES ('a@example.org', '!');
         INSERT INTO engine_sessions (token_hash, user_id, csrf_token, expires_at, ip)
            SELECT 'x', id, 'c', now() + interval '1 day', '203.0.113.1' FROM engine_users;",
    )
    .await
    .unwrap();

    let out = run(&["doctor"], &none);
    assert!(out.contains("user fields PLAIN: no key is set"), "{out}");
    let out = run(&["keys", "status"], &none);
    assert!(
        out.contains("engine_sessions.ip: 0 sealed, 1 plain"),
        "{out}"
    );
    let out = run(&["doctor"], &[]);
    assert!(out.contains("1 value(s) STILL PLAIN"), "{out}");

    // The server seals it when it starts.
    run(&["build"], &[]);
    let (server, _) = serve(&t.url, &site, &dir.path().join("log"), &[]);
    wait_for("the server to seal the stored address", || {
        server.log().contains("sealed 1 account field(s)")
    });
    drop(server);
    let out = run(&["keys", "seal"], &[]);
    assert!(out.contains("sealed 0 value(s)"), "{out}");

    // Its account's address: sealed beside the plain one, then alone.
    let out = run(&["doctor"], &[]);
    assert!(out.contains("ADDRESSES AND NAMES STILL PLAIN"), "{out}");
    let plain = "SELECT count(*) FROM engine_users WHERE email IS NOT NULL";
    run(&["keys", "move-accounts", "--prepare"], &[]);
    assert_eq!(query_i64(t.users(), plain).await.unwrap(), 1);
    let out = run(&["keys", "status"], &[]);
    assert!(out.contains("NOT MOVED"), "{out}");
    let out = run(&["keys", "move-accounts"], &[]);
    assert!(out.contains("1 plain ones cleared"), "{out}");
    assert_eq!(query_i64(t.users(), plain).await.unwrap(), 0);
    run(&["keys", "reindex"], &[]);
    let out = run(&["keys", "status"], &[]);
    assert!(
        out.contains("engine_users.email: 1 sealed, 0 plain"),
        "{out}"
    );
    let out = run(&["user", "list"], &[]);
    assert!(out.contains("a@example.org"), "{out}");
    let out = run(&["doctor"], &[]);
    assert!(
        out.contains("user fields sealed with the site key") && !out.contains("PLAIN"),
        "{out}"
    );

    // Another key without the old one: said, and nothing changes.
    let mut c = Command::new(ENGINE);
    databases(&mut c, &t.url);
    let lost = c
        .args(["keys", "status", "--site", at])
        .env("ENGINE_SECRET_KEY", SECOND)
        .output()
        .unwrap();
    assert!(!lost.status.success());
    assert!(String::from_utf8_lossy(&lost.stdout).contains("NO KEY FOR IT HERE"));

    let both = [
        ("ENGINE_SECRET_KEY", SECOND),
        ("ENGINE_SECRET_KEY_PREVIOUS", SITE_KEY),
    ];
    let out = run(&["keys", "status"], &both);
    assert!(out.contains("engine keys rotate"), "{out}");
    let out = run(&["keys", "rotate"], &both);
    assert!(out.contains("2 data key(s) now wrapped by local:"), "{out}");
    let out = run(&["keys", "status"], &[("ENGINE_SECRET_KEY", SECOND)]);
    assert!(
        out.contains("1 sealed, 0 plain") && !out.contains("rotate"),
        "{out}"
    );
    let entries = "SELECT count(*) FROM engine_audit WHERE object_type = 'user_keys'";
    // A start and an end each: prepare, move, reindex, rotate.
    assert_eq!(query_i64(&t.db, entries).await.unwrap(), 8);
    t.cleanup().await;
}
