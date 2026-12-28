//! Cross-site containment, the request half (roadmap item 11; DECISIONS.md,
//! "Cross-site containment: the gate for many sites in one process"). Two
//! sites run side by side, one `engine serve` process each (process per
//! site), each with its own database, site key, admin origin, user-content
//! origin and payment-webhook secret, and the same account (`ann`) on both.
//! Every credential site A issues is then presented to site B, built the way
//! an attacker holding it would (B's own host names, B's own challenges and
//! forms), and B refuses each one:
//!
//! 1. A's session cookie;
//! 2. A's admin-origin (door) cookie;
//! 3. A's API token;
//! 4. A's emailed sign-in code and link, and A's setup link;
//! 5. A's passkey, both a fresh assertion to B's challenge and a replay of
//!    one A accepted (both sites are `localhost`, so even the relying-party
//!    id matches: only the credential is foreign);
//! 6. a user-content (upload) link signed by A, for a file id and name that
//!    exist on B;
//! 7. a payment webhook signed with A's secret;
//! 8. content A shares as a library (D055): nothing reaches B before B's
//!    admins subscribe, nor from another organisation, and B refuses every
//!    bundle that is unsigned, signed by another key, altered, replayed or
//!    for another organisation, whoever brings it to B's socket.
//!
//! Each refusal is paired with the same credential working on A (or B's own
//! working on B), so a refusal can't come from a broken setup. The Unix-user
//! half (files, database roles, the control socket) is
//! scripts/check-containment.sh, run as root; the database roles' half is
//! engine-db/tests/containment.rs.
//!
//! Needs `--features app,payments`, ENGINE_TEST_DATABASE_URL and Mailpit
//! (ENGINE_TEST_SMTP_URL, ENGINE_TEST_MAILPIT_URL; scripts/test-postgres.sh
//! sets all three). Without them it is skipped like the rest of the suite;
//! host.yml's test-postgres job always has them.

#![cfg(all(feature = "payments", feature = "app"))]

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::*;
use engine_db::testing::TestDb;
use engine_mail::testing::{Mailpit, Received};

const KEY_A: &str = "containment site A key: 0123456789abcdef0123456789";
const KEY_B: &str = "containment site B key: fedcba9876543210fedcba9876";
const PAY_A: &str = "containment-webhook-secret-for-site-a";
const PAY_B: &str = "containment-webhook-secret-for-site-b";
/// A 1×1 PNG.
const PNG: [u8; 70] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0,
    0, 0, 31, 21, 196, 137, 0, 0, 0, 13, 73, 68, 65, 84, 120, 218, 99, 100, 248, 207, 80, 15, 0, 3,
    134, 1, 128, 90, 52, 125, 107, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

struct Site {
    db: String,
    dir: PathBuf,
    port: u16,
    key: &'static str,
}

impl Site {
    fn s(&self) -> &str {
        self.dir.to_str().unwrap()
    }
    fn admin_host(&self) -> String {
        format!("admin.localhost:{}", self.port)
    }
    fn uc_host(&self) -> String {
        format!("uc.localhost:{}", self.port)
    }
}

/// Bob's address, beside Ann's (unique per run, like hers).
fn bob_of(ann: &str) -> String {
    ann.replacen("ann", "bob", 1)
}

fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

async fn pool(db: &str) -> engine_db::Db {
    let mut c = engine_db::DbConfig::new(db.to_string());
    c.max_connections = 1;
    engine_db::Db::connect(&c).await.unwrap()
}

fn sql_text(db: &str, sql: &str) -> String {
    block_on(async {
        let d = pool(&url_of(db, sql)).await;
        let s = engine_db::testing::query_text(&d, &format!("SELECT ({sql})::text"))
            .await
            .unwrap();
        d.close().await;
        s
    })
}

fn sql_exec(db: &str, sql: &str) {
    block_on(async {
        let d = pool(&url_of(db, sql)).await;
        engine_db::testing::exec_sql(&d, sql).await.unwrap();
        d.close().await;
    })
}

/// A copy of the small-app example with its own admin and user-content
/// origins and the fake payment provider, `ann` an editor on it, and one
/// private, cleared upload.
fn make_site(root: &Path, name: &str, db: &str, port: u16, key: &'static str, ann: &str) -> Site {
    let dir = root.join(name);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &dir,
    );
    let site = Site {
        db: db.to_string(),
        dir,
        port,
        key,
    };
    let toml_path = site.dir.join("site.toml");
    let t = std::fs::read_to_string(&toml_path)
        .unwrap()
        .replacen(
            "[auth]\n",
            &format!(
                "[auth]\nadmin_url = \"http://{}\"\ndoor = true\n",
                site.admin_host()
            ),
            1,
        )
        .replacen(
            "[media]\n",
            &format!(
                "[media]\nuser_content_url = \"http://{}\"\n",
                site.uc_host()
            ),
            1,
        );
    std::fs::write(
        &toml_path,
        format!("{t}\n[payments]\nprovider = \"fake\"\ncurrency = \"GBP\"\n"),
    )
    .unwrap();
    let s = site.s();
    let env = [("ENGINE_SECRET_KEY", key)];
    engine_env(db, &["migrate", "--site", s], None, &env);
    engine_env(db, &["build", "--site", s], None, &env);
    engine_env(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            ann,
            "--name",
            "Ann",
            // An editor may also sign in by emailed code (D009).
            "--role",
            "editor",
            "--password-stdin",
        ],
        Some("ann's password, long enough\n"),
        &env,
    );
    // Bob, an editor with no passkey, signs in by emailed code (D009).
    engine_env(
        db,
        &[
            "user",
            "create",
            "--site",
            s,
            "--email",
            &bob_of(ann),
            "--name",
            "Bob",
            "--role",
            "editor",
            "--password-stdin",
        ],
        Some("bob's password, long enough\n"),
        &env,
    );
    // One upload, made private and cleared, as a visitor's file a moderator
    // released: the same id and name on both sites.
    let png = root.join(format!("{name}-upload")).join("receipt.png");
    std::fs::create_dir_all(png.parent().unwrap()).unwrap();
    std::fs::write(&png, PNG).unwrap();
    engine_env(
        db,
        &["media", "add", "--site", s, png.to_str().unwrap()],
        None,
        &env,
    );
    let id = sql_text(db, "SELECT max(id) FROM engine_media");
    let media = site.dir.join("data/media");
    std::fs::create_dir_all(media.join("private")).unwrap();
    std::fs::rename(
        media.join("public").join(&id),
        media.join("private").join(&id),
    )
    .unwrap();
    sql_exec(
        db,
        &format!("UPDATE engine_media SET private = true, quarantine = NULL WHERE id = {id}"),
    );
    site
}

#[tokio::test(flavor = "multi_thread")]
async fn a_site_gets_nothing_from_another() {
    let Some(mail) = Mailpit::from_env("a_site_gets_nothing_from_another") else {
        return;
    };
    let Some(a) = TestDb::create("containment_a").await else {
        return;
    };
    let Some(b) = TestDb::create("containment_b").await else {
        a.cleanup().await;
        return;
    };
    let (ua, ub) = (a.url.clone(), b.url.clone());
    tokio::task::spawn_blocking(move || scenario(&ua, &ub, &mail))
        .await
        .unwrap();
    a.cleanup().await;
    b.cleanup().await;
}

fn scenario(db_a: &str, db_b: &str, mail: &Mailpit) {
    let ann = Mailpit::address("ann");
    let root = tempfile::tempdir().unwrap();
    let (pa, pb) = (free_port(), free_port());
    assert_ne!(pa, pb);
    let a = make_site(root.path(), "site-a", db_a, pa, KEY_A, &ann);
    let b = make_site(root.path(), "site-b", db_b, pb, KEY_B, &ann);
    let run = |s: &Site, pay: &str| {
        let log = root.path().join(format!("{}.log", s.port));
        serve_on(
            s.port,
            &s.db,
            &s.dir,
            &log,
            &[
                ("ENGINE_SECRET_KEY", s.key),
                ("ENGINE_SMTP_URL", &mail.smtp_url),
                ("ENGINE_PAYMENTS_FAKE", "1"),
                ("ENGINE_PAYMENTS_FAKE_SECRET", pay),
            ],
        )
        .0
    };
    let _sa = run(&a, PAY_A);
    let _sb = run(&b, PAY_B);

    session_cookie(&a, &b, &ann);
    door_cookie(&a, &b);
    api_token(&a, &b, &ann);
    setup_link(&a, &b, &ann);
    emailed_code(&a, &b, &ann, mail);
    upload_link(&a, &b);
    webhook(&a, &b);
    shared_content(root.path(), &a, &b);
}

/// A throwaway key that says it is a cell's (never a real one), or the
/// test room's own key for one.
struct Signer(engine_db::records::CellId, ring::signature::Ed25519KeyPair);

impl engine_db::sync_format::CellSigner for Signer {
    fn cell(&self) -> engine_db::records::CellId {
        self.0
    }
    fn sign(&self, m: &[u8]) -> Vec<u8> {
        self.1.sign(m).as_ref().to_vec()
    }
}

/// Content A offers as a library reaches B only after B subscribed, inside
/// one organisation, with the library's own signature.
fn shared_content(root: &Path, a: &Site, b: &Site) {
    use engine_cli::control::socket;
    use engine_db::records::CellId;
    use engine_db::share_format::ShareEnvelope;
    use ring::signature::Ed25519KeyPair;

    let title = "Only for subscribers";
    engine_env(
        &a.db,
        &[
            "content",
            "create",
            "--site",
            a.s(),
            "update",
            "--set",
            &format!("title={title}"),
            "--set",
            "body=Shared.",
            "--publish",
        ],
        None,
        &[("ENGINE_SECRET_KEY", a.key)],
    );
    // What the admins' forms do (tests/shared_content.rs drives those).
    sql_exec(
        &a.db,
        "INSERT INTO engine_share_offers (item_type) VALUES ('update')",
    );
    sql_exec(&a.db, "UPDATE engine_share_site SET offering = true");
    let arrived = || {
        sql_text(
            &b.db,
            &format!("SELECT count(*) FROM content_update WHERE title = '{title}'"),
        )
    };
    let room = TestRoom::new(root);
    room.add_site("site-a", &a.dir, "Acme");
    room.add_site("site-b", &b.dir, "Acme");

    // Offered and signed, but B's admins have not subscribed.
    let out = room.round();
    assert!(out.contains("site-a: signed bundle"), "{out}");
    assert_eq!(arrived(), "0", "no subscription, nothing: {out}");
    let spool = room.0.join("share/site-a");
    let genuine: ShareEnvelope = serde_json::from_str(&read(&spool.join("envelope.json"))).unwrap();
    let zip = std::fs::read(spool.join(format!("{}.zip", genuine.seq))).unwrap();
    // Straight to B's socket with B's own credential, as the room would.
    let bring = |e: &ShareEnvelope, body: &[u8]| {
        let wait = Duration::from_secs(60);
        let a = socket::deliver(&b.dir, e.clone(), &mut &body[..], "test", wait)
            .unwrap()
            .expect("site B answers");
        (a.ok, a.message)
    };
    let (ok, why) = bring(&genuine, &zip);
    assert!(!ok && why.contains("not subscribed"), "{why}");

    // B subscribes: only the genuine bundle is taken.
    sql_exec(
        &b.db,
        "UPDATE engine_share_libraries SET subscribed_at = now(), public_key = offered_key,
            organisation = 'Acme'",
    );
    let cell = CellId::parse(&genuine.library).unwrap();
    // A fixed seed: a test key, not a cell's.
    let stranger = Signer(cell, Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap());
    let own: serde_json::Value =
        serde_json::from_str(&read(&room.0.join("cells/site-a.json"))).unwrap();
    let own = engine_auth::webauthn::unb64(own["pkcs8"].as_str().unwrap()).unwrap();
    let library = Signer(cell, Ed25519KeyPair::from_pkcs8(&own).unwrap());
    let seal = |org: &str, seq: i64, body: &[u8], by: &Signer| {
        let sha = engine_admin::environments::sha256_hex(body);
        ShareEnvelope::seal(org, seq, &sha, body.len() as u64, by)
    };
    let state = || {
        sql_text(
            &b.db,
            "SELECT concat((SELECT count(*) FROM content_update), ' ',
                (SELECT count(*) FROM engine_share_items), ' ',
                (SELECT string_agg(seq::text || imported_at::text, ',') FROM engine_share_libraries))",
        )
    };
    let before = state();
    let next = genuine.seq + 1;
    let mut unsigned = genuine.clone();
    unsigned.signature = String::new();
    let mut later = genuine.clone();
    later.seq = next;
    let mut other_bytes = zip.clone();
    let last = other_bytes.len() - 1;
    other_bytes[last] ^= 1;
    let mut other_library = genuine.clone();
    other_library.library = sql_text(&b.db, "SELECT id FROM engine_cell");
    for (what, e, body, says) in [
        ("unsigned", unsigned, &zip, "not signed"),
        (
            "signed by another key",
            seal("Acme", next, &zip, &stranger),
            &zip,
            "does not match the library's key",
        ),
        ("altered", later, &zip, "does not match the library's key"),
        ("another library", other_library, &zip, "not subscribed"),
        (
            "for another organisation",
            seal("Other", next, &zip, &library),
            &zip,
            "another organisation",
        ),
        (
            "other bytes",
            genuine.clone(),
            &other_bytes,
            "does not match its signed envelope",
        ),
        (
            "genuine, but not a bundle",
            seal("Acme", genuine.seq - 1, b"not a zip", &library),
            &b"not a zip".to_vec(),
            "",
        ),
    ] {
        let (ok, why) = bring(&e, body);
        assert!(!ok && why.contains(says), "{what}: {why}");
        assert_eq!(state(), before, "{what}: a refused bundle changes nothing");
    }

    // In another organisation nothing comes either, subscribed or not.
    room.cmd(&["site", "organisation", "site-b", "Other"]);
    let out = room.round();
    assert!(!out.contains("site-b:"), "{out}");
    assert_eq!(arrived(), "0");
    let (ok, why) = bring(&genuine, &zip);
    assert!(!ok && why.contains("another organisation"), "{why}");
    assert_eq!(arrived(), "0");

    // Back in it, the same subscription works: as a draft.
    room.cmd(&["site", "organisation", "site-b", "Acme"]);
    let out = room.round();
    assert!(out.contains("site-a to site-b: 1 added"), "{out}");
    assert_eq!(arrived(), "1");
    assert_eq!(
        sql_text(
            &b.db,
            &format!("SELECT status FROM content_update WHERE title = '{title}'")
        ),
        "draft"
    );
    // The same bundle again is a replay.
    let (ok, why) = bring(&genuine, &zip);
    assert!(!ok && why.contains("not newer"), "{why}");

    // A site that says it is another's cell is not signed for.
    let id = sql_text(&a.db, "SELECT id FROM engine_cell");
    let b_id = sql_text(&b.db, "SELECT id FROM engine_cell");
    sql_exec(&b.db, &format!("UPDATE engine_cell SET id = '{id}'"));
    let out = room.round();
    assert!(out.contains("site-b: it says it is cell"), "{out}");
    sql_exec(&b.db, &format!("UPDATE engine_cell SET id = '{b_id}'"));
}

/// 1 and 5: A's session cookie, and A's passkey (fresh and replayed).
fn session_cookie(a: &Site, b: &Site, ann: &str) {
    let mut at_a = Browser::new(a.port);
    assert_eq!(at_a.sign_in(ann).status, 303);
    assert_eq!(at_a.get("/account/profile/").status, 200);
    // The whole cookie jar of A's signed-in browser, sent to B.
    let mut at_b = Browser::new(b.port);
    at_b.jar = at_a.jar.clone();
    let r = at_b.get("/account/profile/");
    assert_ne!(r.status, 200, "B took A's session cookie: {}", r.body);
    assert!(!r.body.contains("Ann"), "{}", r.body);
    // Still good on A.
    assert_eq!(at_a.get("/account/profile/").status, 200);

    // A's passkey answering B's own challenge, from B's origin.
    let (r, _) = Browser::new(b.port).sign_in_with_key_of(a.port, ann);
    assert!(
        r.status >= 400,
        "B took A's passkey: {} {}",
        r.status,
        r.body
    );
    // An assertion A accepts, replayed to B.
    let (ok, assertion) = Browser::new(a.port).sign_in_with_key_of(a.port, ann);
    assert_eq!(ok.status, 303, "{}", ok.body);
    let mut at_b = Browser::new(b.port);
    let page = at_b.get("/account/login/");
    let r = at_b.post(
        "/account/passkey/login/",
        &[
            ("_csrf", &hidden(&page.body, "_csrf")),
            ("credential", &assertion),
            ("next", "/admin/"),
        ],
    );
    assert!(
        r.status >= 400,
        "B took A's assertion: {} {}",
        r.status,
        r.body
    );
    assert_ne!(at_b.get("/account/profile/").status, 200);
}

/// 2: A's admin-origin (door) cookie, on B's admin name and on A's.
fn door_cookie(a: &Site, b: &Site) {
    let out = engine_env(
        &a.db,
        &["door", "enrol", "--site", a.s()],
        None,
        &[("ENGINE_SECRET_KEY", a.key)],
    );
    let prefix = format!("http://{}", a.admin_host());
    let path = out
        .split_whitespace()
        .find_map(|w| w.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no enrolment link: {out}"))
        .to_string();
    let mut at_a = Browser::new(a.port);
    let admin_a = a.admin_host();
    let r = at_a.request("GET", &path, None, &[("Host", &admin_a)]);
    assert_eq!(r.status, 303, "{}", r.body);
    assert!(
        at_a.jar.keys().any(|k| k.contains("door")),
        "{:?}",
        at_a.jar
    );
    let through = at_a.request("GET", "/admin/", None, &[("Host", &admin_a)]);
    assert_ne!(through.status, 421, "A's own door refused its cookie");

    let mut at_b = Browser::new(b.port);
    at_b.jar = at_a.jar.clone();
    let hole = Browser::new(b.port).request("GET", "/admin/", None, &[("Host", &b.admin_host())]);
    assert_eq!(hole.status, 421);
    for host in [b.admin_host(), admin_a.clone()] {
        let r = at_b.request("GET", "/admin/", None, &[("Host", &host)]);
        assert_eq!(r.status, 421, "B's door let A's cookie through on {host}");
        assert_eq!(r.body, hole.body);
    }
}

/// 3: A's API token.
fn api_token(a: &Site, b: &Site, ann: &str) {
    let token = block_on(async {
        let d = pool(&users_url(&a.db)).await;
        let id = engine_db::testing::query_i64(
            &d,
            &format!("SELECT id FROM engine_users WHERE email = '{ann}'"),
        )
        .await
        .unwrap();
        let t = engine_api::TokenStore::new(d.clone())
            .create(
                id,
                "containment",
                &[engine_api::tokens::Scope::parse("write").unwrap()],
                None,
            )
            .await
            .unwrap();
        d.close().await;
        t.secret
    });
    let bearer = format!("Bearer {token}");
    let path = "/api/v1/content/update/?status=all";
    let r = Browser::new(a.port).request("GET", path, None, &[("Authorization", &bearer)]);
    assert_eq!(r.status, 200, "A refused its own token: {}", r.body);
    let r = Browser::new(b.port).request("GET", path, None, &[("Authorization", &bearer)]);
    assert_eq!(r.status, 401, "B took A's API token: {}", r.body);
}

/// 4a: A's setup link (enrols a passkey on an account) at B.
fn setup_link(a: &Site, b: &Site, ann: &str) {
    let out = engine_env(
        &a.db,
        &["user", "setup-link", "--site", a.s(), "--email", ann],
        None,
        &[("ENGINE_SECRET_KEY", a.key)],
    );
    // With the door on, the link first passes A's door. At B's admin name
    // that link is the black hole.
    let door = out
        .split_whitespace()
        .find(|w| w.contains("/_engine/door/"))
        .unwrap_or_else(|| panic!("no door link: {out}"));
    let door_path = &door[door.find("/_engine/").unwrap()..];
    let r = Browser::new(b.port).request("GET", door_path, None, &[("Host", &b.admin_host())]);
    assert_eq!(r.status, 421, "B's door took A's setup link");
    let token = Browser::new(a.port).setup_token(&out);
    // B's setup page refuses the token outright...
    let mut at_b = Browser::new(b.port);
    let page = at_b.get(&format!("/account/setup/?token={token}"));
    assert!(
        page.body.contains("This setup link is not valid") && !page.body.contains("name=\"_csrf\""),
        "B's setup page took A's link: {}",
        page.body
    );
    // ... and so does B's passkey enrolment, with a form token from B.
    let csrf = hidden(&at_b.get("/account/login/").body, "_csrf");
    let r = at_b.post(
        "/account/passkey/options/",
        &[("_csrf", &csrf), ("purpose", "setup"), ("token", &token)],
    );
    assert_ne!(r.status, 200, "B took A's setup link: {}", r.body);
    // A takes it.
    let mut at_a = Browser::new(a.port);
    let page = at_a.get(&format!("/account/setup/?token={token}"));
    let r = at_a.post(
        "/account/passkey/options/",
        &[
            ("_csrf", &hidden(&page.body, "_csrf")),
            ("purpose", "setup"),
            ("token", &token),
        ],
    );
    assert_eq!(r.status, 200, "A refused its own setup link: {}", r.body);
}

fn code_and_link(m: &Received) -> (String, String) {
    let code = m
        .text
        .lines()
        .map(str::trim)
        .find(|l| l.len() == 6 && l.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or_else(|| panic!("no code in {}", m.text))
        .to_string();
    let link = m
        .text
        .split_whitespace()
        .find(|w| w.contains("/account/email/link/?token="))
        .unwrap_or_else(|| panic!("no link in {}", m.text));
    (code, link.to_string())
}

/// Ask `site` for an emailed sign-in for `ann`; the browser that asked, its
/// form token, and the code and link mailed for it.
fn ask(site: &Site, ann: &str, mail: &Mailpit) -> (Browser, String, String, String) {
    let mut br = Browser::new(site.port);
    let page = br.get("/account/login/");
    let r = br.post(
        "/account/email/",
        &[("_csrf", &hidden(&page.body, "_csrf")), ("email", ann)],
    );
    assert_eq!(r.status, 303, "{}", r.body);
    let page = br.get(r.location());
    let csrf = hidden(&page.body, "_csrf");
    let ours = format!("localhost:{}/account/email/link/", site.port);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let got = mail.wait_for(ann, 1, Duration::from_secs(30)).unwrap();
        let mine: Vec<_> = got.iter().filter(|m| m.text.contains(&ours)).collect();
        if let Some(m) = mine.first() {
            let (code, link) = code_and_link(m);
            let path = link[link.find("/account/").unwrap()..].to_string();
            return (br, csrf, code, path);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no sign-in mail from {ours}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// 4b: A's emailed code and link at B, in a browser that asked B for one.
fn emailed_code(a: &Site, b: &Site, ann: &str, mail: &Mailpit) {
    let bob = bob_of(ann);
    let (mut at_a, csrf_a, code, link) = ask(a, &bob, mail);
    let (mut at_b, csrf_b, code_b, _) = ask(b, &bob, mail);
    if code != code_b {
        let r = at_b.post(
            "/account/email/code/",
            &[("_csrf", &csrf_b), ("code", &code)],
        );
        assert_eq!(r.status, 401, "B took A's emailed code: {}", r.body);
    }
    let r = at_b.get(&link);
    assert_ne!(r.status, 303, "B took A's emailed link");
    assert_ne!(at_b.get("/account/profile/").status, 200);
    // A's code still signs in on A, in the browser that asked.
    let r = at_a.post(
        "/account/email/code/",
        &[("_csrf", &csrf_a), ("code", &code)],
    );
    assert_eq!(r.status, 303, "A refused its own code: {}", r.body);
}

/// 6: a user-content link signed with A's key, for an id and name B has.
fn upload_link(a: &Site, b: &Site) {
    let id: i64 = sql_text(&b.db, "SELECT max(id) FROM engine_media")
        .parse()
        .unwrap();
    let name = |s: &Site| {
        sql_text(
            &s.db,
            &format!("SELECT name || '.' || ext FROM engine_media WHERE id = {id}"),
        )
    };
    let file = name(b);
    assert_eq!(name(a), file, "the same file on both sites");
    let link = |key: &str| {
        let k = engine_lifecycle::sitekey::SiteKey::from_text(key)
            .unwrap()
            .derive(b"hammerwright user content v1");
        let now = engine_db::Timestamp::now().unix();
        format!(
            "{}{id}/{file}?{}",
            engine_core::usercontent::PREFIX,
            engine_core::usercontent::sign(&k, id, now)
        )
    };
    let get = |s: &Site, path: &str| {
        Browser::new(s.port).request("GET", path, None, &[("Host", &s.uc_host())])
    };
    assert_eq!(get(a, &link(a.key)).status, 200, "A's own link");
    assert_eq!(get(b, &link(b.key)).status, 200, "B's own link");
    let r = get(b, &link(a.key));
    assert_eq!(r.status, 404, "B served a file by A's link");
    assert!(r.body.len() < 64, "{}", r.body);
}

/// 7: a payment webhook signed with A's secret.
fn webhook(a: &Site, b: &Site) {
    let body = br#"{"id":"evt_containment","type":"containment.check"}"#;
    let send = |to: &Site, secret: &str| {
        let sig =
            engine_payments::signature::header(secret, engine_db::Timestamp::now().unix(), body);
        Browser::new(to.port)
            .request_bytes(
                "POST",
                "/_engine/payments/webhook/fake/",
                Some((body.to_vec(), "application/json".into())),
                &[("Hammerwright-Signature", &sig)],
            )
            .status
    };
    assert_eq!(send(a, PAY_A), 200, "A refused its own delivery");
    assert_eq!(send(b, PAY_B), 200, "B refused its own delivery");
    assert_eq!(send(b, PAY_A), 400, "B took a delivery signed for A");
}
