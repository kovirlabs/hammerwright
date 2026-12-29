//! Sealed account fields and the keys that wrap their data keys
//! (engine_lifecycle::userkeys, engine_auth::keys): what a changed or
//! copied value does, changing the key while nodes run, and a key service
//! (a local fake of the transit engine) that goes away. In two databases
//! always, as the four logins of a real site.
//!
//! Needs ENGINE_TEST_DATABASE_URL (skipped otherwise).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use engine_auth::sitekey::SiteKey;
use engine_auth::{Auth, AuthConfig, LogNotifier, Stage};
use engine_db::testing::{SplitDb, exec_sql, query_i64, query_text};
use engine_db::{Db, Pools};
use engine_lifecycle::keysource::{KeyServiceConfig, Keyring};
use engine_lifecycle::userkeys::{Column, SESSION_AGENT, SESSION_IP};
use engine_lifecycle::{Actor, credentials};
use serde_json::{Value as Json, json};

const OLD: &str = "the old site key, 0123456789abcdef0123";
const NEW: &str = "the new site key, 0123456789abcdef0123";

async fn site(test: &str) -> Option<SplitDb> {
    let t = SplitDb::create(test).await?;
    let mut all = engine_lifecycle::migrations();
    all.extend(engine_auth::migrations());
    t.migrate(&all).await.unwrap();
    Some(t)
}

/// A node: its site key, the previous one, a key service.
fn node(
    pools: &Pools,
    key: Option<&str>,
    previous: Option<&str>,
    service: Option<&KeyServiceConfig>,
) -> Auth {
    let k = |t| SiteKey::from_text(t).unwrap();
    let site_key = key.map(|t| match previous {
        Some(p) => k(t).with_previous(&k(p)),
        None => k(t),
    });
    let mut cfg = AuthConfig::from_site(None).unwrap();
    cfg.keyring = Keyring::new(site_key.as_ref(), service)
        .unwrap()
        .map(Arc::new);
    cfg.site_key = site_key;
    let url = "https://example.org";
    Auth::new(pools.clone(), cfg, "Test", url, Arc::new(LogNotifier))
}

/// Accounts `1..=n`.
async fn accounts(db: &Db, n: i64) {
    let sql = format!(
        "INSERT INTO engine_users (email, password_hash)
         SELECT 'u' || i || '@example.org', '!' FROM generate_series(1, {n}) i"
    );
    exec_sql(db, &sql).await.unwrap();
}

async fn text(db: &Db, sql: &str) -> String {
    query_text(db, sql).await.unwrap()
}

async fn count(db: &Db, sql: &str) -> i64 {
    query_i64(db, sql).await.unwrap()
}

async fn sign_in(a: &Auth, user: i64, ip: &str) {
    a.start_session(
        user,
        Stage::Full,
        engine_auth::SignedBy::Passkey,
        Some(ip),
        "Browser/1.0",
    )
    .await
    .unwrap();
}

/// `column` of the account's one session, opened by `a`.
async fn shown(a: &Auth, user: i64, c: Column) -> anyhow::Result<String> {
    let sql = format!(
        "SELECT coalesce({}, 'NULL') FROM engine_sessions WHERE user_id = {user}",
        c.column
    );
    let stored = text(a.db(), &sql).await;
    let mut v = a.user_keys().open(user, &[(c, &stored)]).await?;
    Ok(v.remove(0))
}

const PLAIN: &str = "SELECT count(*) FROM engine_sessions
    WHERE ip NOT LIKE 'v2:%' OR user_agent NOT LIKE 'v2:%'";

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_or_copied_value_does_not_open() {
    let Some(t) = site("ukeys_tamper").await else {
        return;
    };
    let db = t.pools.users();
    accounts(db, 3).await;
    let a = node(&t.pools, Some(OLD), None, None);
    sign_in(&a, 1, "203.0.113.1").await;
    sign_in(&a, 2, "203.0.113.2").await;
    let user = a.user(1).await.unwrap().unwrap();
    a.note_device(&user, "passkey", None, "Firefox/1 Linux", None)
        .await;
    assert_eq!(count(db, PLAIN).await, 0);
    assert_eq!(shown(&a, 1, SESSION_IP).await.unwrap(), "203.0.113.1");
    assert_eq!(shown(&a, 1, SESSION_AGENT).await.unwrap(), "Browser/1.0");
    let name = text(db, "SELECT name FROM engine_known_devices").await;
    assert!(name.starts_with("v2:"), "{name}");
    assert_eq!(count(db, "SELECT count(*) FROM engine_user_keys").await, 2);

    // Another site key opens nothing, and doesn't replace the data key.
    let other = node(&t.pools, Some(NEW), None, None);
    let e = format!("{:#}", shown(&other, 1, SESSION_IP).await.unwrap_err());
    assert!(e.contains("no key for"), "{e}");
    let before = text(
        db,
        "SELECT string_agg(wrapped, ' ' ORDER BY user_id) FROM engine_user_keys",
    )
    .await;
    exec_sql(db, "DELETE FROM engine_sessions WHERE user_id = 1")
        .await
        .unwrap();
    sign_in(&other, 1, "203.0.113.9").await;
    let unset = "SELECT count(*) FROM engine_sessions WHERE user_id = 1 AND ip IS NULL AND user_agent IS NULL";
    assert_eq!(count(db, unset).await, 1, "signed in, nothing stored plain");
    let after = text(
        db,
        "SELECT string_agg(wrapped, ' ' ORDER BY user_id) FROM engine_user_keys",
    )
    .await;
    assert_eq!(before, after);

    // A value copied to another account, and to another column.
    exec_sql(
        db,
        "UPDATE engine_sessions SET ip = (SELECT ip FROM engine_sessions WHERE user_id = 2),
            user_agent = 'x' WHERE user_id = 1",
    )
    .await
    .unwrap();
    assert!(shown(&a, 1, SESSION_IP).await.is_err());
    exec_sql(
        db,
        "UPDATE engine_sessions SET user_agent = ip WHERE user_id = 2",
    )
    .await
    .unwrap();
    assert!(shown(&a, 2, SESSION_AGENT).await.is_err());
    assert!(shown(&a, 2, SESSION_IP).await.is_ok());
    // With its data key copied too.
    exec_sql(
        db,
        "UPDATE engine_user_keys k SET wrapped = o.wrapped FROM engine_user_keys o
            WHERE k.user_id = 1 AND o.user_id = 2",
    )
    .await
    .unwrap();
    let e = format!("{:#}", shown(&a, 1, SESSION_IP).await.unwrap_err());
    assert!(e.contains("another account's"), "{e}");
    // Deleting the account deletes its key.
    exec_sql(db, "DELETE FROM engine_users WHERE id = 2")
        .await
        .unwrap();
    assert_eq!(count(db, "SELECT count(*) FROM engine_user_keys").await, 1);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_from_before_the_key_are_sealed_later() {
    let Some(t) = site("ukeys_later").await else {
        return;
    };
    let db = t.pools.users();
    // More than two batches.
    accounts(db, 1100).await;
    let without = node(&t.pools, None, None, None);
    exec_sql(db, "INSERT INTO engine_sessions (token_hash, user_id, csrf_token, expires_at, ip, user_agent)
            SELECT decode(md5(id::text), 'hex'), id, 'c', now() + interval '1 day', '198.51.100.7', 'B'
            FROM engine_users WHERE id > 1").await.unwrap();
    sign_in(&without, 1, "198.51.100.7").await;
    assert_eq!(count(db, PLAIN).await, 1100);
    assert_eq!(
        shown(&without, 1, SESSION_IP).await.unwrap(),
        "198.51.100.7"
    );
    assert_eq!(without.user_keys().seal_stored().await.unwrap(), 0);
    // A browser can't make its plain name look sealed.
    without
        .start_session(
            2,
            Stage::Full,
            engine_auth::SignedBy::Passkey,
            None,
            "v2:AAAA",
        )
        .await
        .unwrap();
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM engine_sessions WHERE user_agent LIKE 'v2:%'"
        )
        .await,
        0
    );

    // Two nodes start at once with the key, while people sign in.
    let (a, b) = (
        node(&t.pools, Some(OLD), None, None),
        node(&t.pools, Some(OLD), None, None),
    );
    let c = a.clone();
    let (x, y, ()) = tokio::join!(
        a.user_keys().seal_stored(),
        b.user_keys().seal_stored(),
        async {
            for u in 1..40 {
                sign_in(&c, u, "198.51.100.8").await;
            }
        }
    );
    // Each may have left a row the other held at that moment.
    let rest = a.user_keys().seal_stored().await.unwrap();
    assert_eq!(x.unwrap() + y.unwrap() + rest, 2200, "each value once");
    assert_eq!(count(db, PLAIN).await, 0);
    assert_eq!(a.user_keys().seal_stored().await.unwrap(), 0);
    assert_eq!(shown(&b, 1000, SESSION_IP).await.unwrap(), "198.51.100.7");
    // Sealed, then without the key: an error, not noise.
    assert!(shown(&without, 1000, SESSION_IP).await.is_err());
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rotation_goes_on_where_it_stopped() {
    let Some(t) = site("ukeys_resume").await else {
        return;
    };
    let db = t.pools.users();
    accounts(db, 450).await;
    let old = node(&t.pools, Some(OLD), None, None);
    let all: Vec<i64> = (1..=450).collect();
    for u in &all {
        sign_in(&old, *u, "203.0.113.5").await;
    }
    let k = SiteKey::from_text(OLD).unwrap();
    let totp = k.seal(1, "JBSWY3DPEHPK3PXP").unwrap();
    exec_sql(
        db,
        &format!("UPDATE engine_users SET totp_secret = '{totp}' WHERE id = 1"),
    )
    .await
    .unwrap();
    let wanted = [("api.key".to_string(), "sk_live".to_string())].into();
    credentials::replace_all(&t.pools.site, &k, &wanted)
        .await
        .unwrap();

    let both = node(&t.pools, Some(NEW), Some(OLD), None);
    let actor = Actor::cli(Some("tester".into()));
    let to = both
        .user_keys()
        .ring()
        .unwrap()
        .writer()
        .current()
        .await
        .unwrap();
    let left = format!("SELECT count(*) FROM engine_user_keys WHERE key_id <> '{to}'");
    let stop = both
        .rotate_keys(&actor, |_| anyhow::bail!("stopped by the test"))
        .await;
    assert!(stop.is_err());
    assert_eq!(count(db, &left).await, 250, "one batch is done");
    // Both halves are readable meanwhile.
    for u in [1, 450] {
        assert_eq!(shown(&both, u, SESSION_IP).await.unwrap(), "203.0.113.5");
    }
    let r = both.rotate_keys(&actor, |_| Ok(())).await.unwrap();
    assert_eq!((r.keys.rewrapped, r.keys.failed.len()), (250, 0));
    assert_eq!((r.totp, r.credentials), (0, 0), "done by the first run");
    assert_eq!(count(db, &left).await, 0);

    // The old key is no longer needed for anything.
    let new = node(&t.pools, Some(NEW), None, None);
    for u in [1, 200, 201, 450] {
        assert_eq!(shown(&new, u, SESSION_IP).await.unwrap(), "203.0.113.5");
    }
    new.check_totp_storage().await.unwrap();
    let c = credentials::Credentials::load(&t.pools.site, new.config().site_key.as_ref())
        .await
        .unwrap();
    assert_eq!(c.get("api.key").unwrap().expose(), "sk_live");

    // Each run is in the log, without keys.
    let site_db = &t.pools.site;
    let log = "FROM engine_audit WHERE object_type = 'user_keys'";
    let actions = text(
        site_db,
        &format!("SELECT string_agg(action, ' ' ORDER BY id) {log}"),
    )
    .await;
    assert_eq!(actions, "rotate_start rotate_stopped rotate_start rotate");
    let all = text(
        site_db,
        "SELECT string_agg(a::text, ' ') FROM engine_audit a WHERE object_type = 'user_keys'",
    )
    .await;
    assert!(all.contains(&to) && all.contains("250"), "{all}");
    let wrapped = text(db, "SELECT wrapped FROM engine_user_keys WHERE user_id = 1").await;
    assert!(
        !all.contains(&wrapped) && !all.contains("site key, 0123"),
        "{all}"
    );

    // A damaged key is named and holds nobody else up.
    let back = node(&t.pools, Some(OLD), Some(NEW), None);
    exec_sql(
        db,
        "UPDATE engine_user_keys SET wrapped = 'AAAA' WHERE user_id = 7",
    )
    .await
    .unwrap();
    let r = back.rotate_keys(&actor, |_| Ok(())).await.unwrap();
    assert_eq!(r.keys.rewrapped, 449);
    assert_eq!(r.keys.failed.keys().collect::<Vec<_>>(), [&7]);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nodes_go_on_during_a_rotation() {
    let Some(t) = site("ukeys_nodes").await else {
        return;
    };
    let db = t.pools.users();
    accounts(db, 600).await;
    // One node was restarted with the new key, the other not yet: it has
    // the new key as its other one.
    let a = node(&t.pools, Some(NEW), Some(OLD), None);
    let b = node(&t.pools, Some(OLD), Some(NEW), None);
    for u in 1..=300 {
        sign_in(&b, u, "203.0.113.5").await;
    }
    let actor = Actor::cli(None);
    let write = |n: Auth, users: std::ops::RangeInclusive<i64>| async move {
        for u in users {
            // Old accounts read, new ones get a key, on either node.
            assert_eq!(shown(&n, u, SESSION_IP).await.unwrap(), "203.0.113.5");
            sign_in(&n, u + 300, "203.0.113.6").await;
        }
    };
    let (r1, r2, (), ()) = tokio::join!(
        a.rotate_keys(&actor, |_| Ok(())),
        a.rotate_keys(&actor, |_| Ok(())),
        write(a.clone(), 1..=150),
        write(b.clone(), 151..=300),
    );
    let done = r1.unwrap().keys.rewrapped + r2.unwrap().keys.rewrapped;
    // The second node restarted with the new key too: the last run.
    let last = a.rotate_keys(&actor, |_| Ok(())).await.unwrap().keys;
    assert!(last.failed.is_empty());
    // 300 before, and the 150 the second node made with the old key.
    assert_eq!(done + last.rewrapped, 450, "each once");
    let new = node(&t.pools, Some(NEW), None, None);
    for u in 1..=600 {
        let ip = if u <= 300 {
            "203.0.113.5"
        } else {
            "203.0.113.6"
        };
        assert_eq!(shown(&new, u, SESSION_IP).await.unwrap(), ip, "{u}");
    }
    t.cleanup().await;
}

// ----- the key service --------------------------------------------------------

/// A transit engine: encrypt and decrypt batches with associated data, a
/// token, key versions.
struct Fake {
    versions: Mutex<Vec<[u8; 32]>>,
    down: AtomicBool,
    calls: Mutex<Vec<String>>,
}

const TOKEN: &str = "test-token";

impl Fake {
    fn start() -> (Arc<Fake>, u16) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let f = Arc::new(Fake {
            versions: Mutex::new(vec![[1; 32]]),
            down: AtomicBool::new(false),
            calls: Mutex::default(),
        });
        let me = f.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let (mut s, me) = (s.unwrap(), me.clone());
                std::thread::spawn(move || {
                    if me.down.load(Ordering::SeqCst) {
                        return; // closed without an answer
                    }
                    let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
                    let (head, body) = loop {
                        let n = s.read(&mut chunk).unwrap();
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                            continue;
                        };
                        let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .map_or(0, |v| v.trim().parse().unwrap());
                        if buf.len() >= i + 4 + len {
                            break (head, buf[i + 4..].to_vec());
                        }
                    };
                    let (status, answer) =
                        me.answer(&head, &serde_json::from_slice(&body).unwrap());
                    let answer = answer.to_string();
                    write!(
                        s,
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                        answer.len()
                    )
                    .unwrap();
                });
            }
        });
        (f, port)
    }

    fn answer(&self, head: &str, body: &Json) -> (u16, Json) {
        let path = head.split(' ').nth(1).unwrap().to_string();
        self.calls.lock().unwrap().push(path.clone());
        if !head.contains(&format!("x-vault-token: {TOKEN}\r\n")) {
            return (403, json!({ "errors": ["permission denied"] }));
        }
        let versions = self.versions.lock().unwrap();
        let bytes = |v: &Json| STANDARD.decode(v.as_str().unwrap()).unwrap();
        let nonce = [9u8; 12];
        let cipher = |v: usize| {
            versions
                .get(v.wrapping_sub(1))
                .map(|k| ChaCha20Poly1305::new(Key::from_slice(k)))
        };
        let one = |i: &Json| -> Json {
            let aad = bytes(&i["associated_data"]);
            if path == "/v1/transit/encrypt/site" {
                let msg = &bytes(&i["plaintext"])[..];
                let v = versions.len();
                let ct = cipher(v)
                    .unwrap()
                    .encrypt(Nonce::from_slice(&nonce), Payload { msg, aad: &aad })
                    .unwrap();
                return json!({ "ciphertext": format!("vault:v{v}:{}", STANDARD.encode(ct)), "key_version": v });
            }
            let mut parts = i["ciphertext"].as_str().unwrap().splitn(3, ':').skip(1);
            let v: usize = parts.next().unwrap()[1..].parse().unwrap();
            let msg = &STANDARD.decode(parts.next().unwrap()).unwrap()[..];
            match cipher(v).and_then(|c| {
                c.decrypt(Nonce::from_slice(&nonce), Payload { msg, aad: &aad })
                    .ok()
            }) {
                Some(p) => json!({ "plaintext": STANDARD.encode(p) }),
                None => json!({ "error": "cipher: message authentication failed" }),
            }
        };
        let results: Vec<Json> = body["batch_input"]
            .as_array()
            .unwrap()
            .iter()
            .map(one)
            .collect();
        let bad = results.iter().any(|r| r.get("error").is_some());
        (
            if bad { 400 } else { 200 },
            json!({ "data": { "batch_results": results } }),
        )
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_service_wraps_and_its_absence_never_means_plain_text() {
    let Some(t) = site("ukeys_service").await else {
        return;
    };
    let db = t.pools.users();
    accounts(db, 10).await;
    let (fake, port) = Fake::start();
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, format!("{TOKEN}\n")).unwrap();
    let cfg = KeyServiceConfig {
        url: format!("http://127.0.0.1:{port}"),
        key: "site".into(),
        mount: "transit".into(),
        token_file: Some(token.to_str().unwrap().into()),
        ca_file: None,
        retiring: false,
    };
    // A site that had its keys wrapped by the site key moves over.
    let local = node(&t.pools, Some(OLD), None, None);
    sign_in(&local, 1, "203.0.113.1").await;
    let a = node(&t.pools, Some(OLD), None, Some(&cfg));
    sign_in(&a, 2, "203.0.113.2").await;
    let actor = Actor::cli(None);
    let r = a.rotate_keys(&actor, |_| Ok(())).await.unwrap();
    assert_eq!(
        (r.keys.rewrapped, r.keys.to.as_str()),
        (1, "transit:transit/site:v1")
    );
    let service_only = node(&t.pools, None, None, Some(&cfg));
    assert_eq!(
        shown(&service_only, 1, SESSION_IP).await.unwrap(),
        "203.0.113.1"
    );

    // Unwrapped once, kept a while: not a request per use.
    let n = fake.calls.lock().unwrap().len();
    for _ in 0..5 {
        shown(&service_only, 1, SESSION_IP).await.unwrap();
    }
    assert_eq!(fake.calls.lock().unwrap().len(), n);

    // Its key gets a new version.
    fake.versions.lock().unwrap().push([2; 32]);
    assert_eq!(shown(&a, 2, SESSION_IP).await.unwrap(), "203.0.113.2");
    let r = a.rotate_keys(&actor, |_| Ok(())).await.unwrap();
    assert_eq!(
        (r.keys.rewrapped, r.keys.to.as_str()),
        (2, "transit:transit/site:v2")
    );

    // Copied to another account, the service refuses it.
    exec_sql(
        db,
        "INSERT INTO engine_user_keys SELECT 3, key_id, wrapped, wrapped_at
            FROM engine_user_keys WHERE user_id = 1",
    )
    .await
    .unwrap();
    sign_in(&a, 3, "203.0.113.3").await;
    let unset = |u: i64| {
        format!(
            "SELECT count(*) FROM engine_sessions WHERE user_id = {u} AND ip IS NULL AND user_agent IS NULL"
        )
    };
    assert_eq!(count(db, &unset(3)).await, 1);
    exec_sql(db, "DELETE FROM engine_user_keys WHERE user_id = 3")
        .await
        .unwrap();

    // Down: people still sign in, nothing is stored plain, errors say what
    // is wrong, and a rotation changes nothing.
    fake.down.store(true, Ordering::SeqCst);
    let b = node(&t.pools, Some(OLD), None, Some(&cfg));
    for u in [1, 4] {
        exec_sql(
            db,
            &format!("DELETE FROM engine_sessions WHERE user_id = {u}"),
        )
        .await
        .unwrap();
        sign_in(&b, u, "203.0.113.4").await;
        assert_eq!(count(db, &unset(u)).await, 1, "account {u}");
    }
    let e = format!("{:#}", shown(&b, 2, SESSION_IP).await.unwrap_err());
    assert!(
        e.contains("key service at http://127.0.0.1") && e.contains("can't be reached"),
        "{e}"
    );
    assert!(b.rotate_keys(&actor, |_| Ok(())).await.is_err());
    exec_sql(
        db,
        "UPDATE engine_sessions SET ip = '203.0.113.4' WHERE user_id = 4",
    )
    .await
    .unwrap();
    assert!(b.user_keys().seal_stored().await.is_err());
    assert_eq!(count(db, "SELECT count(*) FROM engine_user_keys").await, 2);
    fake.down.store(false, Ordering::SeqCst);

    // A token the service doesn't take.
    std::fs::write(&token, "wrong").unwrap();
    let c = node(&t.pools, None, None, Some(&cfg));
    let e = format!("{:#}", shown(&c, 2, SESSION_IP).await.unwrap_err());
    assert!(
        e.contains("permission denied") && !e.contains("wrong"),
        "{e}"
    );
    std::fs::write(&token, TOKEN).unwrap();
    assert_eq!(shown(&c, 2, SESSION_IP).await.unwrap(), "203.0.113.2");

    // And back to the site key.
    let leaving = KeyServiceConfig {
        retiring: true,
        ..cfg
    };
    let d = node(&t.pools, Some(OLD), None, Some(&leaving));
    assert_eq!(d.user_keys().seal_stored().await.unwrap(), 1);
    d.rotate_keys(&actor, |_| Ok(())).await.unwrap();
    assert_eq!(shown(&local, 2, SESSION_IP).await.unwrap(), "203.0.113.2");
    assert_eq!(shown(&local, 4, SESSION_IP).await.unwrap(), "203.0.113.4");
    t.cleanup().await;
}

/// The migration's down step: accounts and sessions stay, unreadable
/// values go.
#[tokio::test(flavor = "multi_thread")]
async fn going_back_empties_what_was_sealed() {
    let Some(t) = site("ukeys_down").await else {
        return;
    };
    let db = t.pools.users();
    accounts(db, 2).await;
    sign_in(&node(&t.pools, Some(OLD), None, None), 1, "203.0.113.1").await;
    sign_in(&node(&t.pools, None, None, None), 2, "203.0.113.2").await;
    let sql = include_str!("../migrations/postgres/0014_user_keys.sql");
    let (up, down) = sql.split_once("-- migrate:down").unwrap();
    let owner = t.owners.users();
    exec_sql(owner, down).await.unwrap();
    let kept = "SELECT string_agg(coalesce(ip, '-'), ' ' ORDER BY user_id) FROM engine_sessions";
    assert_eq!(text(db, kept).await, "- 203.0.113.2");
    exec_sql(owner, up).await.unwrap();
    t.cleanup().await;
}
