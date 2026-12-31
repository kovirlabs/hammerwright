//! The test harness shared by the end-to-end tests: the real `engine`
//! binary against a throwaway database, driven over HTTP with cookie jars.
//!
//! It is also compiled in the default static build (tests/themes.rs,
//! tests/generate.rs), so every engine crate it names must be in engine-cli's
//! `[dev-dependencies]`. Check with `cargo test -p engine-cli --no-run`.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use engine_auth::webauthn::softkey::SoftKey;

pub const ENGINE: &str = env!("CARGO_BIN_EXE_engine");

/// The site key test servers get (encrypts TOTP secrets).
pub const SITE_KEY: &str = "test site key: 0123456789abcdef0123456789abcdef";

pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let name = e.file_name();
        if name == "public" || name.to_string_lossy().starts_with('.') {
            continue;
        }
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to.join(&name));
        } else if name == "site.toml" {
            // These tests sign administrators in with passwords; the
            // passkey and backup rule (D008) has its own tests (`passkeys`
            // and `backup` in engine-auth). Administrators still never
            // sign in by emailed code (D009).
            let t = std::fs::read_to_string(e.path()).unwrap();
            let t = if t.contains("[auth]\n") {
                t.replacen("[auth]\n", "[auth]\nadmin_passkeys = 0\n", 1)
            } else {
                format!("{t}\n[auth]\nadmin_passkeys = 0\n")
            };
            std::fs::write(to.join(&name), t).unwrap();
        } else {
            std::fs::copy(e.path(), to.join(&name)).unwrap();
        }
    }
}

/// The database accounts are in, of the site whose own is at `db`: that
/// one, or the users database [`engine_db::testing::TestDb`] made beside it
/// under `ENGINE_TEST_USERS_DATABASE`.
pub fn users_url(db: &str) -> String {
    if !engine_db::testing::split() {
        return db.to_string();
    }
    let path = db.split('?').next().unwrap();
    let name = path.rsplit('/').next().unwrap();
    engine_db::testing::with_database(db, &engine_db::roles::users_database(name))
}

/// The database `sql` is for: the accounts' when it names one of their
/// tables. (A statement can't name tables of both.)
pub fn url_of(db: &str, sql: &str) -> String {
    const ACCOUNTS: [&str; 23] = [
        "engine_users",
        "engine_user_roles",
        "engine_roles",
        "engine_role_requests",
        "engine_sessions",
        "engine_passkey",
        "engine_recovery_codes",
        "engine_setup_links",
        "engine_password_resets",
        "engine_email_",
        "engine_auth_",
        "engine_oidc_",
        "engine_saml_",
        "engine_notices",
        "engine_notify_prefs",
        "engine_alerts",
        "engine_known_devices",
        "engine_not_me",
        "engine_door_",
        "engine_org",
        "engine_api_tokens",
        "engine_outbox",
        "engine_user_keys",
    ];
    if ACCOUNTS.iter().any(|t| sql.contains(t)) {
        users_url(db)
    } else {
        db.to_string()
    }
}

/// Point `c` at the site's database `db`, and at its users database when it
/// has one.
pub fn databases(c: &mut Command, db: &str) {
    c.env("ENGINE_DATABASE_URL", db).envs(users_env(db));
}

/// The setting that names the users database of the site at `db`, when it
/// has one: `.envs(users_env(db))`.
pub fn users_env(db: &str) -> Option<(&'static str, String)> {
    engine_db::testing::split().then(|| ("ENGINE_DATABASE_USERS_URL", users_url(db)))
}

/// The id of the account `email` on the site at `db` with the key `key`:
/// addresses are stored sealed, so SQL can't look for one.
pub fn account_id(db: &str, key: &str, email: &str) -> i64 {
    let (url, key, email) = (users_url(db), key.to_string(), email.to_string());
    let look = async move {
        let mut c = engine_db::DbConfig::new(url);
        c.max_connections = 1;
        let d = engine_db::Db::connect(&c).await.unwrap();
        let key = engine_auth::sitekey::SiteKey::from_text(&key).unwrap();
        let mut cfg = engine_auth::AuthConfig::from_site(None).unwrap();
        cfg.keyring = engine_lifecycle::keysource::Keyring::new(Some(&key), None)
            .unwrap()
            .map(std::sync::Arc::new);
        let log = std::sync::Arc::new(engine_auth::LogNotifier);
        let auth = engine_auth::Auth::new(d.clone(), cfg, "Test", "http://localhost", log);
        let user = auth.user_by_email(&email).await.unwrap();
        d.close().await;
        user.unwrap_or_else(|| panic!("no account {email}")).id
    };
    // On a thread of its own: callers are in a runtime or not.
    std::thread::spawn(|| tokio::runtime::Runtime::new().unwrap().block_on(look))
        .join()
        .unwrap()
}

pub fn engine(db_url: &str, args: &[&str], stdin: Option<&str>) -> String {
    engine_env(db_url, args, stdin, &[])
}

/// [`engine`] with extra environment variables (e.g. bucket credentials).
pub fn engine_env(
    db_url: &str,
    args: &[&str],
    stdin: Option<&str>,
    env: &[(&str, &str)],
) -> String {
    let mut c = Command::new(ENGINE);
    databases(&mut c, db_url);
    c.env("ENGINE_DATABASE_MAX_CONNECTIONS", "3")
        .env("ENGINE_SECRET_KEY", SITE_KEY);
    // The caller's variables win (a site key of its own, for one).
    for (k, v) in env {
        c.env(k, v);
    }
    let mut c = c
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(s) = stdin {
        c.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    }
    let out = c.wait_with_output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "engine {args:?} failed:\n{text}");
    text
}

pub struct Server {
    pub child: Child,
    pub log: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // A failing test shows what the server said: the only way to tell
        // a slow publish from a lost one after the fact.
        if std::thread::panicking() {
            // Straight to stderr: the test harness's capture would swallow
            // `eprintln!` from this (non-test) thread.
            let log = self.log();
            let tail: Vec<&str> = log.lines().rev().take(80).collect();
            let mut out = format!(
                "--- last lines of the engine's log ({}):\n",
                self.log.display()
            );
            for l in tail.into_iter().rev() {
                out.push_str(l);
                out.push('\n');
            }
            let _ = std::io::stderr().write_all(out.as_bytes());
        }
    }
}

impl Server {
    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

#[derive(Debug)]
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub bytes: Vec<u8>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    pub fn location(&self) -> &str {
        self.header("location").unwrap_or("")
    }
}

/// A browser: one cookie jar.
pub struct Browser {
    pub port: u16,
    pub jar: BTreeMap<String, String>,
    /// Every Set-Cookie header seen (for flag checks).
    pub set_cookies: Vec<String>,
}

pub fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.windows(2).position(|w| w == b"\r\n") {
        let size =
            usize::from_str_radix(String::from_utf8_lossy(&rest[..i]).trim(), 16).unwrap_or(0);
        if size == 0 {
            break;
        }
        out.extend_from_slice(&rest[i + 2..i + 2 + size]);
        rest = &rest[i + 2 + size + 2..];
    }
    out
}

impl Browser {
    pub fn new(port: u16) -> Self {
        Browser {
            port,
            jar: BTreeMap::new(),
            set_cookies: Vec::new(),
        }
    }

    pub fn request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<String>,
        extra: &[(&str, &str)],
    ) -> Resp {
        let body = body.map(|b| {
            (
                b.into_bytes(),
                "application/x-www-form-urlencoded".to_string(),
            )
        });
        self.request_bytes(method, path, body, extra)
    }

    /// A request with any body and content type.
    pub fn request_bytes(
        &mut self,
        method: &str,
        path: &str,
        body: Option<(Vec<u8>, String)>,
        extra: &[(&str, &str)],
    ) -> Resp {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        // `Host` may be given in `extra` (requests under another name).
        let host = if extra.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
            String::new()
        } else {
            format!("Host: localhost:{}\r\n", self.port)
        };
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\n{host}Connection: close\r\nUser-Agent: wrought-test\r\n"
        );
        if !self.jar.is_empty() {
            let c: Vec<String> = self.jar.iter().map(|(k, v)| format!("{k}={v}")).collect();
            req.push_str(&format!("Cookie: {}\r\n", c.join("; ")));
        }
        for (k, v) in extra {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some((b, ct)) = &body {
            req.push_str(&format!(
                "Content-Type: {ct}\r\nContent-Length: {}\r\n",
                b.len()
            ));
        }
        req.push_str("\r\n");
        let mut bytes = req.into_bytes();
        if let Some((b, _)) = &body {
            bytes.extend_from_slice(b);
        }
        // The server may answer before reading a refused body (413).
        let _ = s.write_all(&bytes);
        let mut raw = Vec::new();
        if let Err(e) = s.read_to_end(&mut raw) {
            panic!(
                "{method} {path}: no complete answer within 30 s ({e}); got {} bytes: {}",
                raw.len(),
                String::from_utf8_lossy(&raw[..raw.len().min(300)])
            );
        }
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("{method} {path}: no answer; {} bytes", raw.len()));
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let mut body = raw[split + 4..].to_vec();
        let mut lines = head.lines();
        let status: u16 = lines
            .next()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        if headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"))
        {
            body = dechunk(&body);
        }
        for (k, v) in &headers {
            if k.eq_ignore_ascii_case("set-cookie") {
                self.set_cookies.push(v.clone());
                let (kv, attrs) = v.split_once(';').unwrap_or((v, ""));
                let (name, value) = kv.split_once('=').unwrap();
                if attrs.contains("Max-Age=0") {
                    self.jar.remove(name);
                } else {
                    self.jar.insert(name.to_string(), value.to_string());
                }
            }
        }
        Resp {
            status,
            headers,
            body: String::from_utf8_lossy(&body).to_string(),
            bytes: body,
        }
    }

    /// POST `multipart/form-data`: text fields and files (field, file
    /// name, bytes).
    pub fn multipart(
        &mut self,
        path: &str,
        fields: &[(&str, &str)],
        files: &[(&str, &str, &[u8])],
    ) -> Resp {
        let boundary = "----hammerwrighttestboundary7MA4YWxkTrZu0gW";
        let mut b: Vec<u8> = Vec::new();
        for (k, v) in fields {
            b.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
                )
                .as_bytes(),
            );
        }
        for (k, name, data) in files {
            b.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            );
            b.extend_from_slice(data);
            b.extend_from_slice(b"\r\n");
        }
        b.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        self.request_bytes(
            "POST",
            path,
            Some((b, format!("multipart/form-data; boundary={boundary}"))),
            &[],
        )
    }

    /// A JSON API call with a bearer token.
    pub fn api(
        &mut self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<&str>,
        extra: &[(&str, &str)],
    ) -> Resp {
        let auth = format!("Bearer {token}");
        let mut h: Vec<(&str, &str)> = vec![("Authorization", auth.as_str())];
        h.extend_from_slice(extra);
        self.request_bytes(
            method,
            path,
            body.map(|b| (b.as_bytes().to_vec(), "application/json".to_string())),
            &h,
        )
    }

    pub fn get(&mut self, path: &str) -> Resp {
        self.request("GET", path, None, &[])
    }

    pub fn post(&mut self, path: &str, form: &[(&str, &str)]) -> Resp {
        self.post_with(path, form, &[])
    }

    pub fn post_with(
        &mut self,
        path: &str,
        form: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Resp {
        let body = form
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        self.request("POST", path, Some(body), headers)
    }

    /// Sign in; returns the final response of the sign-in POST.
    /// Sign in with a password (only for accounts that may use one:
    /// passwords on, not an administrator).
    pub fn login(&mut self, email: &str, password: &str) -> Resp {
        let page = self.get("/account/login/");
        let csrf = hidden(&page.body, "_csrf");
        self.post(
            "/account/login/",
            &[
                ("_csrf", &csrf),
                ("email", email),
                ("password", password),
                ("next", "/admin/"),
            ],
        )
    }

    /// Sign `email` in with a software passkey, going to `/admin/` (a 303
    /// on success). The first time on this server, a setup link from
    /// `engine user setup-link` enrols the passkey.
    pub fn sign_in(&mut self, email: &str) -> Resp {
        let origin = format!("http://localhost:{}", self.port);
        let id = (self.port, email.to_string());
        let mut key = KEYS.lock().unwrap().remove(&id);
        if key.is_none() {
            key = Some(self.enrol(email));
            // The setup link signed in; start again signed out.
            self.jar.clear();
        }
        let mut key = key.unwrap();
        let page = self.get("/account/login/");
        let csrf = hidden(&page.body, "_csrf");
        let opts = self.post(
            "/account/passkey/options/",
            &[("_csrf", &csrf), ("purpose", "login")],
        );
        assert_eq!(opts.status, 200, "passkey options: {}", opts.body);
        let opts: serde_json::Value = serde_json::from_str(&opts.body).unwrap();
        let credential = key.get(&opts, &origin);
        let r = self.post(
            "/account/passkey/login/",
            &[
                ("_csrf", &csrf),
                ("credential", &credential),
                ("next", "/admin/"),
            ],
        );
        KEYS.lock().unwrap().insert(id, key);
        r
    }

    /// A fresh passkey assertion from `email`'s software passkey (enrolled
    /// by [`Self::sign_in`]) answering a `confirm` challenge: a step-up
    /// check such as turning passwords on. `csrf`: the session's token.
    #[allow(dead_code)]
    pub fn confirm(&mut self, email: &str, csrf: &str) -> String {
        self.answer(email, csrf, "confirm")
    }

    /// [`Self::confirm`] for a challenge of another `purpose`.
    pub fn answer(&mut self, email: &str, csrf: &str, purpose: &str) -> String {
        let origin = format!("http://localhost:{}", self.port);
        let id = (self.port, email.to_string());
        let mut key = KEYS
            .lock()
            .unwrap()
            .remove(&id)
            .expect("sign in with `sign_in` first");
        let opts = self.post(
            "/account/passkey/options/",
            &[("_csrf", csrf), ("purpose", purpose)],
        );
        assert_eq!(opts.status, 200, "passkey options: {}", opts.body);
        let opts: serde_json::Value = serde_json::from_str(&opts.body).unwrap();
        let credential = key.get(&opts, &origin);
        KEYS.lock().unwrap().insert(id, key);
        credential
    }

    /// A passkey sign-in on this server with the software passkey `email`
    /// enrolled on the server at port `key_of` (by [`Self::sign_in`]): a
    /// containment check presents another site's passkey. The assertion
    /// answers this server's own challenge, from this server's origin, so
    /// only the credential itself is foreign. Returns the answer and the
    /// assertion sent.
    #[allow(dead_code)]
    pub fn sign_in_with_key_of(&mut self, key_of: u16, email: &str) -> (Resp, String) {
        let origin = format!("http://localhost:{}", self.port);
        let id = (key_of, email.to_string());
        let mut key = KEYS
            .lock()
            .unwrap()
            .remove(&id)
            .expect("sign in on that server with `sign_in` first");
        let page = self.get("/account/login/");
        let csrf = hidden(&page.body, "_csrf");
        let opts = self.post(
            "/account/passkey/options/",
            &[("_csrf", &csrf), ("purpose", "login")],
        );
        assert_eq!(opts.status, 200, "passkey options: {}", opts.body);
        let opts: serde_json::Value = serde_json::from_str(&opts.body).unwrap();
        let credential = key.get(&opts, &origin);
        KEYS.lock().unwrap().insert(id, key);
        let r = self.post(
            "/account/passkey/login/",
            &[
                ("_csrf", &csrf),
                ("credential", &credential),
                ("next", "/admin/"),
            ],
        );
        (r, credential)
    }

    /// The setup token in `engine user setup-link`'s output. With the
    /// admin door on, the link enrols this browser at the door first (on
    /// the admin name, through this server) and redirects to the setup page.
    pub fn setup_token(&mut self, out: &str) -> String {
        let from = |s: &str| {
            s.split("token=")
                .nth(1)
                .and_then(|t| t.split(['&', ' ', '\n']).next())
                .map(str::to_string)
        };
        if let Some(t) = from(out) {
            return t;
        }
        let link = out
            .split_whitespace()
            .find(|w| w.contains("/_engine/door/"))
            .unwrap_or_else(|| panic!("no setup link in: {out}"));
        let rest = link.split_once("://").map(|(_, r)| r).unwrap_or(link);
        let (host, path) = rest.split_at(rest.find('/').unwrap());
        let r = self.request("GET", path, None, &[("Host", host)]);
        from(r.location()).unwrap_or_else(|| panic!("the door link led to {r:?}"))
    }

    /// How far this browser gets towards a privileged role through the role
    /// choice (D039) with the session it has: add a first passkey, then
    /// choose `role`. Empty: it isn't even signed in.
    #[allow(dead_code)]
    pub fn reach_through_choice(&mut self, role: &str) -> Vec<&'static str> {
        let mut reached = Vec::new();
        let page = self.get("/account/passkeys/");
        if page.status != 200 {
            return reached;
        }
        reached.push("signed in");
        let csrf = hidden(&page.body, "_csrf");
        let opts = self.post(
            "/account/passkey/options/",
            &[("_csrf", &csrf), ("purpose", "register")],
        );
        let Ok(opts) = serde_json::from_str::<serde_json::Value>(&opts.body) else {
            return reached;
        };
        let origin = format!("http://localhost:{}", self.port);
        let credential = SoftKey::new().create(&opts, &origin);
        let r = self.post(
            "/account/passkeys/",
            &[
                ("_csrf", &csrf),
                ("action", "add"),
                ("credential", &credential),
            ],
        );
        if r.status != 303 || r.location().starts_with("/account/login/") {
            return reached;
        }
        reached.push("added a passkey");
        let r = self.post("/admin/role-choice/", &[("_csrf", &csrf), ("role", role)]);
        if (r.status, r.location()) == (303, "/admin/") {
            reached.push("chose the role");
        }
        reached
    }

    /// Register a software passkey for `email` through a setup link.
    fn enrol(&mut self, email: &str) -> SoftKey {
        let (db, site, key) = SITES
            .lock()
            .unwrap()
            .get(&self.port)
            .cloned()
            .expect("sign_in needs a server started by `serve`");
        let out = engine_env(
            &db,
            &[
                "user",
                "setup-link",
                "--site",
                site.to_str().unwrap(),
                "--email",
                email,
            ],
            None,
            &[("ENGINE_SECRET_KEY", &key)],
        );
        let token = self.setup_token(&out);
        let page = self.get(&format!("/account/setup/?token={token}"));
        let csrf = hidden(&page.body, "_csrf");
        let opts = self.post(
            "/account/passkey/options/",
            &[("_csrf", &csrf), ("purpose", "setup"), ("token", &token)],
        );
        assert_eq!(opts.status, 200, "setup options: {}", opts.body);
        let opts: serde_json::Value = serde_json::from_str(&opts.body).unwrap();
        let mut key = SoftKey::new();
        let credential = key.create(&opts, &format!("http://localhost:{}", self.port));
        let r = self.post(
            "/account/setup/",
            &[
                ("_csrf", &csrf),
                ("token", &token),
                ("credential", &credential),
                ("name", "test key"),
            ],
        );
        assert!(r.status < 400, "setup for {email}: {} {}", r.status, r.body);
        key
    }
}

/// Software passkeys of test accounts, by server port and address.
static KEYS: LazyLock<Mutex<BTreeMap<(u16, String), SoftKey>>> = LazyLock::new(Default::default);
/// The database, site and site key of each server [`serve_on`] started,
/// by port.
static SITES: LazyLock<Mutex<BTreeMap<u16, Served>>> = LazyLock::new(Default::default);
/// A served site: its database URL, folder and site key.
type Served = (String, PathBuf, String);

/// Value of a hidden input `name` in a page.
pub fn hidden(html: &str, name: &str) -> String {
    let needle = format!("name=\"{name}\" value=\"");
    let i = html
        .find(&needle)
        .unwrap_or_else(|| panic!("no hidden `{name}` in:\n{html}"))
        + needle.len();
    html[i..].split('"').next().unwrap().to_string()
}

pub fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

pub fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// The kernel's ephemeral (local) port range, from which outgoing
/// connections and `bind(0)` take ports.
pub fn ephemeral_ports() -> std::ops::RangeInclusive<u16> {
    let text = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .unwrap_or_else(|_| "32768 60999".into());
    let mut it = text
        .split_whitespace()
        .filter_map(|x| x.parse::<u16>().ok());
    let lo = it.next().unwrap_or(32768);
    let hi = it.next().unwrap_or(60999);
    lo..=hi
}

/// The first of `candidates` that is free now and not claimed by another
/// test process on this host, for a test that needs a port known in
/// advance (a redirect URI registered at a provider). The claim is a lock
/// on `<temp>/hammerwright-test-port-<port>.lock`, held until the returned
/// [`FixedPort`] is dropped (or the process ends): two test runs at once
/// would otherwise both see a port free and then both bind it. Guard:
/// every candidate must be outside the ephemeral range, where any outgoing
/// connection could hold it at the moment the server binds.
pub fn fixed_port(candidates: &[u16]) -> FixedPort {
    let eph = ephemeral_ports();
    for p in candidates {
        assert!(
            !eph.contains(p),
            "fixed test port {p} lies in the ephemeral port range {eph:?}: an outgoing \
             connection can take it at any time; use a port below {}",
            eph.start()
        );
    }
    for &port in candidates {
        let path = std::env::temp_dir().join(format!("hammerwright-test-port-{port}.lock"));
        let Ok(file) = std::fs::File::create(&path) else {
            continue;
        };
        if file.try_lock().is_ok() && std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return FixedPort { port, _claim: file };
        }
    }
    panic!("none of the test ports {candidates:?} is free")
}

/// A port from [`fixed_port`], claimed for this process while it lives.
pub struct FixedPort {
    pub port: u16,
    _claim: std::fs::File,
}

/// Start `engine serve` for `site` on a free port and wait until it
/// answers. `env` adds variables (e.g. ENGINE_SMTP_URL).
pub fn serve(db: &str, site: &Path, log: &Path, env: &[(&str, &str)]) -> (Server, u16) {
    serve_on(free_port(), db, site, log, env)
}

/// [`serve`] on a given port (tests whose redirect URIs are registered
/// elsewhere, e.g. at a sign-in provider).
pub fn serve_on(
    port: u16,
    db: &str,
    site: &Path,
    log: &Path,
    env: &[(&str, &str)],
) -> (Server, u16) {
    let logf = std::fs::File::create(log).unwrap();
    let mut cmd = Command::new(ENGINE);
    databases(&mut cmd, db);
    cmd.args([
        "serve",
        "--site",
        site.to_str().unwrap(),
        "--port",
        &port.to_string(),
    ])
    .env("ENGINE_DATABASE_MAX_CONNECTIONS", "4")
    .env("ENGINE_SECRET_KEY", SITE_KEY)
    .env("ENGINE_PUBLIC_URL", format!("http://localhost:{port}"))
    .stdout(Stdio::from(logf.try_clone().unwrap()))
    .stderr(Stdio::from(logf));
    for (k, v) in env {
        cmd.env(k, v);
    }
    let child = cmd.spawn().unwrap();
    served(port, db, site);
    // A site key of the caller's (sites side by side) signs its links too.
    if let Some((_, k)) = env.iter().find(|(k, _)| *k == "ENGINE_SECRET_KEY")
        && let Some(e) = SITES.lock().unwrap().get_mut(&port)
    {
        e.2 = k.to_string();
    }
    let server = Server {
        child,
        log: log.to_path_buf(),
    };
    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "engine serve did not start:\n{}",
            server.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // The engine listens before it has connected to the database (listen
    // first); a request that needs the full server (the health endpoint)
    // waits for the start, so it is done when this returns.
    let ready = std::panic::catch_unwind(|| Browser::new(port).get("/_engine/health"));
    if ready.is_err() {
        // Its last words may come just after it hung up.
        std::thread::sleep(Duration::from_secs(1));
        panic!("engine serve stopped:\n{}", server.log());
    }
    (server, port)
}

/// Turn password sign-in on for a site (off by default; never for
/// administrators), for tests whose other accounts sign in with one.
pub fn passwords_on(db: &str, site: &Path) {
    engine(
        db,
        &[
            "user",
            "passwords",
            "--site",
            site.to_str().unwrap(),
            "on",
            "--accept-risk",
        ],
        None,
    );
}

/// Note a server a test started itself, so [`Browser::sign_in`] can make
/// setup links for it ([`serve_on`] does this).
pub fn served(port: u16, db: &str, site: &Path) {
    SITES
        .lock()
        .unwrap()
        .insert(port, (db.to_string(), site.to_path_buf(), SITE_KEY.into()));
    // A new server on this port has new accounts.
    KEYS.lock().unwrap().retain(|(p, _), _| *p != port);
}

/// A control room of its own under `root`, on no interface: tests make its
/// rounds with `engine control-room share` (D055).
#[allow(dead_code)]
pub struct TestRoom(pub std::path::PathBuf);

#[allow(dead_code)]
impl TestRoom {
    pub fn new(root: &Path) -> TestRoom {
        let r = TestRoom(root.join("room"));
        r.cmd(&[
            "init",
            "--origin",
            "http://localhost:8443",
            "--endpoint",
            "host.example.org:51820",
        ]);
        r
    }

    pub fn cmd(&self, args: &[&str]) -> String {
        let out = std::process::Command::new(ENGINE)
            .args(["control-room", "--state", self.0.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "control-room {args:?}: {err}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    pub fn add_site(&self, name: &str, path: &Path, organisation: &str) {
        self.cmd(&[
            "site",
            "add",
            name,
            path.to_str().unwrap(),
            "--organisation",
            organisation,
        ]);
    }

    /// One round: what happened, a line each.
    pub fn round(&self) -> String {
        self.cmd(&["share"])
    }
}
