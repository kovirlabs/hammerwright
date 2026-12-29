//! Uniform refusals: an outsider cannot tell from an answer's status,
//! headers, body, size or time whether an account, a token or a private
//! page exists (DECISIONS.md, "Uniform refusals on account pages").
//!
//! The answers are compared in the normal suite. The timing test is
//! `#[ignore]`d, because a busy machine makes it flaky:
//! `scripts/check-refusals.sh` runs it alone, pinned to two CPUs.
//!
//! Needs the `app` features (`--all-features`), ENGINE_TEST_DATABASE_URL,
//! ENGINE_TEST_SMTP_URL and ENGINE_TEST_MAILPIT_URL (scripts/test-postgres.sh);
//! skipped otherwise.

#![cfg(all(feature = "forms", feature = "mail", feature = "roles"))]

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use common::*;
use engine_auth::secret;
use engine_db::testing::{TestDb, exec_sql, query_i64};
use engine_mail::testing::Mailpit;
use tokio::runtime::Handle;

const PW: &str = "a long enough password";
const WRONG: &str = "not the right password";

/// The kinds of account, all with names of one length. `nobody` and
/// `noone-` have none.
const ACCOUNTS: [&str; 4] = ["member", "keyed-", "closed", "admin-"];
const NOBODY: &str = "nobody";
const NOONE: &str = "noone-";

struct Site {
    db: engine_db::Db,
    url: String,
    rt: Handle,
    port: u16,
    /// Addresses of this run end in it (the mail sink is shared).
    run: String,
    dir: tempfile::TempDir,
    _server: Server,
}

impl Site {
    /// small-app with `n` accounts of each kind: a password, only a
    /// passkey's unusable one, switched off, and an administrator with a
    /// password left from before.
    fn start(url: &str, db: engine_db::Db, rt: Handle, mail: &Mailpit, n: usize) -> Site {
        let dir = tempfile::tempdir().unwrap();
        let site = dir.path().join("site");
        copy_dir(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
            &site,
        );
        // Visitors come from networks of their own (`Visitor::net`).
        let cfg = site.join("site.toml");
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(!text.contains("[control]"));
        std::fs::write(
            &cfg,
            format!("{text}\n[control]\ntrusted_proxies = [\"127.0.0.1\"]\n"),
        )
        .unwrap();
        let s = site.to_str().unwrap();
        engine(url, &["migrate", "--site", s], None);
        engine(url, &["build", "--site", s], None);
        engine(
            url,
            &[
                "user",
                "create",
                "--site",
                s,
                "--email",
                "first@example.test",
                "--role",
                "editor",
                "--password-stdin",
            ],
            Some(&format!("{PW}\n")),
        );
        passwords_on(url, &site);
        let run = Mailpit::address("x")[1..].to_string();
        let hash = "(SELECT password_hash FROM engine_users ORDER BY id LIMIT 1)";
        // Stored plain, as an older site has them, then moved.
        let sealed = |to: bool| format!("UPDATE engine_account_sealing SET sealed = {to}");
        rt.block_on(exec_sql(&db, &sealed(false))).unwrap();
        for (kind, hash, active) in [
            ("member", hash, true),
            ("keyed-", "'!unusable!x'", true),
            ("closed", hash, false),
            ("admin-", hash, true),
        ] {
            rt.block_on(exec_sql(
                &db,
                &format!(
                    "INSERT INTO engine_users (email, name, password_hash, active, email_verified_at) \
                     SELECT '{kind}' || lpad(g::text, 3, '0') || '{run}', 'Someone', {hash}, \
                     {active}, now() FROM generate_series(0, {n}) g"
                ),
            ))
            .unwrap();
        }
        rt.block_on(exec_sql(
            &db,
            "INSERT INTO engine_user_roles (user_id, role) SELECT id, 'admin' \
             FROM engine_users WHERE email LIKE 'admin-%'",
        ))
        .unwrap();
        engine(url, &["keys", "move-accounts", "--site", s], None);
        let (server, port) = serve(
            url,
            &site,
            &dir.path().join("serve.log"),
            &[("ENGINE_SMTP_URL", &mail.smtp_url)],
        );
        Site {
            db,
            url: url.to_string(),
            rt,
            port,
            run,
            dir,
            _server: server,
        }
    }

    fn address(&self, kind: &str, n: usize) -> String {
        format!("{kind}{n:03}{}", self.run)
    }

    fn count(&self, sql: &str) -> i64 {
        self.rt.block_on(query_i64(&self.db, sql)).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.rt.block_on(exec_sql(&self.db, sql)).unwrap()
    }
}

/// A visitor on a network of its own, so no limit is shared.
struct Visitor {
    b: Browser,
    net: String,
    csrf: String,
}

impl Visitor {
    fn new(port: u16) -> Visitor {
        static NET: AtomicU32 = AtomicU32::new(0);
        let n = NET.fetch_add(1, Ordering::Relaxed);
        let mut b = Browser::new(port);
        let page = b.get("/account/login/");
        assert_eq!(page.status, 200, "{}", page.body);
        let csrf = hidden(&page.body, "_csrf");
        let net = format!("10.{}.{}.{}", 100 + (n >> 16), (n >> 8) & 255, n & 255);
        Visitor { b, net, csrf }
    }

    fn post(&mut self, path: &str, form: &[(&str, &str)]) -> Resp {
        let mut f = vec![("_csrf", self.csrf.as_str())];
        f.extend_from_slice(form);
        self.b
            .post_with(path, &f, &[("X-Forwarded-For", self.net.as_str())])
    }
}

/// What an account page does with an address.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ask {
    Password,
    Recovery,
    Reset,
    EmailSignIn,
    /// A wrong code after asking for an emailed sign-in.
    EmailCode,
    /// With a password and with a passkey.
    Register,
    RegisterPasskey,
}

const ASKS: [Ask; 7] = [
    Ask::Password,
    Ask::Recovery,
    Ask::Reset,
    Ask::EmailSignIn,
    Ask::EmailCode,
    Ask::Register,
    Ask::RegisterPasskey,
];

impl Ask {
    /// The steps before the one that is compared.
    fn prepare(self, v: &mut Visitor, email: &str) {
        if self == Ask::EmailCode {
            assert_eq!(v.post("/account/email/", &[("email", email)]).status, 303);
        }
    }

    fn send(self, v: &mut Visitor, email: &str) -> Resp {
        match self {
            Ask::Password => v.post("/account/login/", &[("email", email), ("password", WRONG)]),
            Ask::Recovery => v.post(
                "/account/recover/",
                &[("email", email), ("code", "ABCD-EFGH-IJKL-MNOP")],
            ),
            Ask::Reset => v.post("/account/reset/", &[("email", email)]),
            Ask::EmailSignIn => v.post("/account/email/", &[("email", email)]),
            // Not six digits: never right by chance.
            Ask::EmailCode => v.post("/account/email/code/", &[("code", "12345")]),
            Ask::Register => v.post(
                "/account/register/",
                &[
                    ("name", "Someone"),
                    ("email", email),
                    ("method", "password"),
                    ("password", PW),
                    ("website", ""),
                ],
            ),
            Ask::RegisterPasskey => v.post(
                "/account/register/",
                &[("name", "Someone"), ("email", email), ("website", "")],
            ),
        }
    }

    fn expected(self) -> u16 {
        match self {
            Ask::Password | Ask::Recovery | Ask::EmailCode => 401,
            Ask::Reset | Ask::Register | Ask::RegisterPasskey => 200,
            Ask::EmailSignIn => 303,
        }
    }
}

/// Everything an outsider sees, without what differs on every request:
/// CSRF tokens, cookie values, the date and what the visitor sent.
fn seen(r: &Resp, sent: &[&str]) -> (u16, Vec<String>, String) {
    let mask = |s: &str| {
        let mut s = s.to_string();
        for v in sent.iter().filter(|v| !v.is_empty()) {
            s = s.replace(v, "SENT").replace(&url_encode(v), "SENT");
        }
        s
    };
    let mut headers: Vec<String> = r
        .headers
        .iter()
        .map(|(k, v)| {
            let k = k.to_ascii_lowercase();
            let v = match k.as_str() {
                "date" => String::new(),
                "set-cookie" => {
                    let (name, rest) = v.split_once('=').unwrap();
                    let (value, attrs) = rest.split_once(';').unwrap_or((rest, ""));
                    format!("{name}=({} bytes);{attrs}", value.len())
                }
                _ => mask(v),
            };
            format!("{k}: {v}")
        })
        .collect();
    headers.sort();
    (r.status, headers, mask(&r.body))
}

async fn with_site(name: &str, n: usize, f: impl FnOnce(&Site, &Mailpit) + Send + 'static) {
    let Some(mail) = Mailpit::from_env(name) else {
        return;
    };
    let Some(t) = TestDb::create(name).await else {
        return;
    };
    let (url, db, rt) = (t.url.clone(), t.db.clone(), Handle::current());
    tokio::task::spawn_blocking(move || f(&Site::start(&url, db, rt, &mail, n), &mail))
        .await
        .unwrap();
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refusals_say_nothing_about_accounts_tokens_or_pages() {
    with_site("refusals", 9, |s, mail| {
        addresses(s);
        counted_alike(s);
        mail_only_to_accounts(s, mail);
        dead_tokens(s);
        private_pages(s);
        unknown_passkey(s);
    })
    .await;
}

/// The same answer for every kind of account and for none.
fn addresses(s: &Site) {
    for (i, ask) in ASKS.into_iter().enumerate() {
        let answer = |kind: &str| {
            let email = s.address(kind, i);
            let mut v = Visitor::new(s.port);
            ask.prepare(&mut v, &email);
            let r = ask.send(&mut v, &email);
            assert_eq!(r.status, ask.expected(), "{ask:?} {kind}: {}", r.body);
            let csrf = v.csrf.clone();
            seen(&r, &[&email, &csrf])
        };
        let nobody = answer(NOBODY);
        for kind in ACCOUNTS {
            assert_eq!(answer(kind), nobody, "{ask:?}: {kind} and nobody");
        }
    }
}

/// Wrong emailed codes count against an address with an account and one
/// without: afterwards the password is refused for both alike.
fn counted_alike(s: &Site) {
    let walk = |kind: &str| -> Vec<u16> {
        let email = s.address(kind, 8);
        let mut v = Visitor::new(s.port);
        Ask::EmailCode.prepare(&mut v, &email);
        let mut out: Vec<u16> = (0..6)
            .map(|_| Ask::EmailCode.send(&mut v, &email).status)
            .collect();
        let mut other = Visitor::new(s.port);
        out.push(Ask::Password.send(&mut other, &email).status);
        out.push(Ask::Recovery.send(&mut other, &email).status);
        out
    };
    let nobody = walk(NOBODY);
    assert_eq!(nobody, [401, 401, 401, 401, 401, 401, 429, 429]);
    for kind in ACCOUNTS {
        assert_eq!(walk(kind), nobody, "{kind} and nobody");
    }
}

/// Nothing is mailed to, and no usable token stored for, an address
/// without an account; owners get their messages.
fn mail_only_to_accounts(s: &Site, mail: &Mailpit) {
    let index = |a: Ask| ASKS.iter().position(|x| *x == a).unwrap();
    for (ask, what) in [
        (Ask::Reset, "/account/reset/confirm/"),
        (Ask::EmailSignIn, "/account/email/link/"),
        (Ask::Register, "already"),
        (Ask::RegisterPasskey, "already"),
    ] {
        let got = mail
            .wait_for(&s.address("member", index(ask)), 1, Duration::from_secs(30))
            .unwrap();
        assert!(got[0].text.contains(what), "{ask:?}: {}", got[0].text);
    }
    for ask in [
        Ask::Password,
        Ask::Recovery,
        Ask::Reset,
        Ask::EmailSignIn,
        Ask::EmailCode,
    ] {
        let to = s.address(NOBODY, index(ask));
        assert!(mail.messages_to(&to).unwrap().is_empty(), "{ask:?}: {to}");
        let closed = s.address("closed", index(ask));
        assert!(mail.messages_to(&closed).unwrap().is_empty(), "{closed}");
    }
    assert!(
        s.count("SELECT count(*) FROM engine_email_signins WHERE user_id IS NULL") > 0,
        "the same row is stored for every address"
    );
    assert_eq!(
        s.count(
            "SELECT count(*) FROM engine_password_resets r JOIN engine_users u \
             ON u.id = r.user_id WHERE NOT u.active OR u.id IN \
             (SELECT user_id FROM engine_user_roles WHERE role = 'admin')"
        ),
        0,
        "no reset link for an account that may not use a password"
    );
}

/// A link that was used, one that ran out and one that never was.
fn dead_tokens(s: &Site) {
    let user = s.count("SELECT min(id) FROM engine_users");
    s.sql(
        "INSERT INTO engine_organisations (name, created_at, updated_at) \
         VALUES ('Forge', now(), now())",
    );
    let org = s.count("SELECT max(id) FROM engine_organisations");
    let store = |table: &str, used: bool| {
        let token = secret::token();
        let hash: String = secret::hash_token(&token)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let (until, at) = if used {
            ("now() + interval '1 hour'", "now()")
        } else {
            ("now() - interval '1 minute'", "NULL")
        };
        if table == "engine_org_invitations" {
            s.sql(&format!(
                "INSERT INTO {table} (token_hash, org_id, role, created_at, expires_at, \
                 accepted_at) VALUES ('\\x{hash}', {org}, 'member', now(), \
                 {until}, {at})"
            ));
        } else {
            s.sql(&format!(
                "INSERT INTO {table} (token_hash, user_id, created_at, expires_at, used_at) \
                 VALUES ('\\x{hash}', {user}, now(), {until}, {at})"
            ));
        }
        token
    };
    for (table, path) in [
        ("engine_password_resets", "/account/reset/confirm/"),
        ("engine_email_verifications", "/account/verify/"),
        ("engine_setup_links", "/account/setup/"),
        ("engine_org_invitations", "/account/invitation/"),
    ] {
        let mut answers = Vec::new();
        for token in [secret::token(), store(table, true), store(table, false)] {
            let mut v = Visitor::new(s.port);
            let page = v.b.get(&format!("{path}?token={token}"));
            assert!((400..500).contains(&page.status), "{path}: {}", page.status);
            let csrf = v.csrf.clone();
            let mut all = vec![seen(&page, &[&token, &csrf])];
            // Posting to it, and asking for passkey options with it.
            let r = v.post(
                path,
                &[
                    ("token", token.as_str()),
                    ("password", PW),
                    ("password_again", PW),
                    ("action", "create"),
                    ("credential", "{}"),
                ],
            );
            all.push(seen(&r, &[&token, &csrf]));
            let r = v.post(
                "/account/passkey/options/",
                &[("purpose", "setup"), ("token", token.as_str())],
            );
            assert_eq!(r.status, 403, "{}", r.body);
            all.push(seen(&r, &[&token, &csrf]));
            answers.push(all);
        }
        assert_eq!(answers[1], answers[0], "{path}: used and unknown");
        assert_eq!(answers[2], answers[0], "{path}: expired and unknown");
    }
}

/// A draft and nothing at all; an item of the admin and none.
fn private_pages(s: &Site) {
    let site = s.dir.path().join("site");
    engine(
        &s.url,
        &[
            "content",
            "create",
            "--site",
            site.to_str().unwrap(),
            "update",
            "--set",
            "title=Secret plan",
            "--set",
            "body=Soon.",
        ],
        None,
    );
    let id = s.count("SELECT id FROM content_update WHERE slug = 'secret-plan'");
    let get = |path: String| {
        let r = Browser::new(s.port).get(&path);
        assert_ne!(r.status, 200, "{path}");
        seen(&r, &[&path])
    };
    assert_eq!(
        get("/updates/secret-plan/".into()),
        get("/updates/secret-plot/".into())
    );
    for tail in ["", "preview/"] {
        let (a, b) = (id.to_string(), (id + 1).to_string());
        assert_eq!(a.len(), b.len());
        assert_eq!(
            get(format!("/admin/content/update/{a}/{tail}")),
            get(format!("/admin/content/update/{b}/{tail}")),
            "{tail}"
        );
    }
}

/// Passkey sign-in names no account: the options are the same for
/// everyone, with no list of passkeys.
fn unknown_passkey(s: &Site) {
    let mut v = Visitor::new(s.port);
    let r = v.post(
        "/account/passkey/options/",
        &[("purpose", "login"), ("email", &s.address("keyed-", 0))],
    );
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("\"allowCredentials\":[]"), "{}", r.body);
}

// ----- time -----------------------------------------------------------------

/// Samples per kind of address.
const ROUNDS: usize = 60;

/// Median and its standard error (from the median absolute deviation, so
/// a few slow outliers don't widen it), in milliseconds.
fn median(samples: &[f64]) -> (f64, f64) {
    let mid = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.0
    };
    let m = mid(&mut samples.to_vec());
    let mad = mid(&mut samples.iter().map(|x| (x - m).abs()).collect());
    (m, 1.2533 * 1.4826 * mad / (samples.len() as f64).sqrt())
}

/// Every kind of address takes the same time, for each question.
///
/// Samples are interleaved, each round in another order, so drift of the
/// machine falls on all alike. Two sets of addresses without an account
/// measure the noise: the tolerance is five standard errors of the
/// difference, plus what those two sets differ by, plus [`FLOOR_MS`].
#[tokio::test(flavor = "multi_thread")]
#[ignore = "timing: run by scripts/check-refusals.sh on pinned CPUs"]
async fn refusals_take_the_same_time() {
    with_site("refusals_time", ASKS.len() * ROUNDS, |s, _| {
        // Waiting for the disk is most of the time and nearly all of the
        // noise; without it an extra statement or two shows.
        s.sql(
            "DO $$ BEGIN EXECUTE format('ALTER DATABASE %I SET synchronous_commit = off', \
             current_database()); END $$",
        );
        s.sql(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
        );
        let mut slow = Vec::new();
        for (i, ask) in ASKS.into_iter().enumerate() {
            let kinds: Vec<&str> = [NOBODY, NOONE].into_iter().chain(ACCOUNTS).collect();
            let mut ms = vec![Vec::with_capacity(ROUNDS); kinds.len()];
            for round in 0..ROUNDS {
                let email = |k: usize| s.address(kinds[k], i * ROUNDS + round);
                let mut visitors: Vec<Visitor> = (0..kinds.len())
                    .map(|k| {
                        let mut v = Visitor::new(s.port);
                        ask.prepare(&mut v, &email(k));
                        v
                    })
                    .collect();
                // A new order every round (Fisher-Yates), so that no kind
                // always follows the same other.
                let mut order: Vec<usize> = (0..kinds.len()).collect();
                for i in (1..order.len()).rev() {
                    let b = secret::random_bytes(4);
                    let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
                    order.swap(i, n % (i + 1));
                }
                for k in order {
                    // Follow-ups of the requests before fall on any kind
                    // alike, the order being random.
                    std::thread::sleep(Duration::from_millis(25));
                    let start = Instant::now();
                    let r = ask.send(&mut visitors[k], &email(k));
                    ms[k].push(start.elapsed().as_secs_f64() * 1e3);
                    assert_eq!(r.status, ask.expected(), "{ask:?} {}", kinds[k]);
                }
            }
            let m: Vec<(f64, f64)> = ms.iter().map(|v| median(v)).collect();
            let none = (m[0].0 + m[1].0) / 2.0;
            let control = (m[0].0 - m[1].0).abs();
            for (k, kind) in kinds.iter().enumerate().skip(2) {
                let se = (m[k].1.powi(2) + (m[0].1.powi(2) + m[1].1.powi(2)) / 4.0).sqrt();
                let tolerance = 5.0 * se + control + FLOOR_MS;
                let diff = m[k].0 - none;
                println!(
                    "{ask:?} {kind}: {:.3} ms, without an account {none:.3} ms, \
                     difference {diff:+.3}, tolerance {tolerance:.3}",
                    m[k].0
                );
                if diff.abs() > tolerance {
                    slow.push(format!(
                        "{ask:?} {kind}: {diff:+.3} ms (over {tolerance:.3})"
                    ));
                }
            }
        }
        assert!(slow.is_empty(), "an outsider can time these: {slow:#?}");
    })
    .await;
}

/// Differences below this are not counted: finding a row in an index and
/// not finding it differ by some microseconds.
const FLOOR_MS: f64 = 0.25;
