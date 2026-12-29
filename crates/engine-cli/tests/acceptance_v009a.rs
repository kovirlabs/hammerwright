//! The v0.0.9a acceptance walk (roadmap item 11; run by
//! scripts/check-acceptance-v009a.sh): one site served by the stock `engine`
//! binary with its own admin origin (behind the door) and user-content
//! origin, walked the way its first people use it:
//!
//! 1. the first administrator opens a setup link, registers a passkey and
//!    finishes the backup step (a recovery code set confirmed by typing a
//!    code back, D008); before that the admin sends them to the step;
//! 2. the admin answers only on its own origin, and only through the door;
//! 3. a second super-admin; the first asks for an editor to become an
//!    administrator (a privileged role change, R15), which waits until the
//!    second approves it;
//! 4. notifications: the sign-in from a new browser is in the first
//!    administrator's notices;
//! 5. a visitor's upload (the support form's screenshot) is handed out only
//!    from the user-content origin, by a signed link.
//!
//! Inbound mail to a handler, payments against the fake provider and
//! organisations with row-level security are walked by the suites the
//! script runs beside this one (engine-mail `inbound`, engine-cli
//! `payments`/`two_sites`/`organisations`, engine-auth `orgs`, engine-db
//! `containment`).
//!
//! Needs `--features app`, ENGINE_TEST_DATABASE_URL and Mailpit
//! (ENGINE_TEST_SMTP_URL); skipped without them like the rest of the suite.

#![cfg(feature = "app")]

mod common;

use std::path::{Path, PathBuf};

use common::*;
use engine_db::testing::TestDb;
use engine_mail::testing::Mailpit;

const KEY: &str = "acceptance v0.0.9a site key: 0123456789abcdef01";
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
}

impl Site {
    fn s(&self) -> &str {
        self.dir.to_str().unwrap()
    }
    fn admin(&self) -> String {
        format!("admin.localhost:{}", self.port)
    }
    fn uc(&self) -> String {
        format!("uc.localhost:{}", self.port)
    }
    fn cli(&self, args: &[&str], stdin: Option<&str>) -> String {
        let mut a = args.to_vec();
        a.extend(["--site", self.s()]);
        engine_env(&self.db, &a, stdin, &[("ENGINE_SECRET_KEY", KEY)])
    }
    fn sql(&self, sql: &str) -> String {
        block_on(async {
            let mut c = engine_db::DbConfig::new(self.db.clone());
            c.max_connections = 1;
            let d = engine_db::Db::connect(&c).await.unwrap();
            let s = engine_db::testing::query_text(&d, &format!("SELECT ({sql})::text"))
                .await
                .unwrap();
            d.close().await;
            s
        })
    }
}

fn block_on<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

/// Every hidden input of the first form in `html` that holds `marker`.
fn hiddens(html: &str, marker: &str) -> Vec<(String, String)> {
    let start = html.find(marker).unwrap_or(0);
    let form = &html[html[..start].rfind("<form").unwrap_or(0)..];
    let form = &form[..form.find("</form>").unwrap_or(form.len())];
    let attr = |tag: &str, name: &str| {
        let n = format!("{name}=\"");
        tag.find(&n)
            .map(|i| tag[i + n.len()..].split('"').next().unwrap().to_string())
    };
    form.split("<input")
        .skip(1)
        .map(|t| &t[..t.find('>').unwrap_or(t.len())])
        .filter(|t| t.contains("type=\"hidden\""))
        .filter_map(|t| Some((attr(t, "name")?, attr(t, "value").unwrap_or_default())))
        .collect()
}

fn make_site(root: &Path, db: &str, port: u16) -> Site {
    let dir = root.join("site");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/small-app"),
        &dir,
    );
    let site = Site {
        db: db.to_string(),
        dir,
        port,
    };
    let toml = site.dir.join("site.toml");
    // `copy_dir` turns the passkey rule off for the other tests; the walk
    // runs with the default (one passkey plus a confirmed backup, D008).
    let t = std::fs::read_to_string(&toml)
        .unwrap()
        .replacen("admin_passkeys = 0\n", "", 1)
        .replacen(
            "[auth]\n",
            &format!(
                "[auth]\nadmin_url = \"http://{}\"\ndoor = true\n",
                site.admin()
            ),
            1,
        )
        .replacen(
            "[media]\n",
            &format!("[media]\nuser_content_url = \"http://{}\"\n", site.uc()),
            1,
        );
    std::fs::write(&toml, t).unwrap();
    site.cli(&["migrate"], None);
    site.cli(&["build"], None);
    site
}

/// Let browser `b` through the admin's door (an enrolment link from the
/// host shell, as an operator hands it over).
fn through_door(b: &mut Browser, site: &Site) {
    let out = site.cli(&["door", "enrol"], None);
    let prefix = format!("http://{}", site.admin());
    let path = out
        .split_whitespace()
        .find_map(|w| w.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no enrolment link: {out}"))
        .to_string();
    let r = b.request("GET", &path, None, &[("Host", &site.admin())]);
    assert_eq!(r.status, 303, "door enrolment: {}", r.body);
}

/// The backup step (D008): a recovery code set, confirmed by typing its
/// first code back; every code of the account's set is then confirmed.
fn backup_step(b: &mut Browser, site: &Site, email: &str) {
    let step = b.get("/account/backup/");
    assert_eq!(step.status, 200, "{}", step.body);
    let mut form: Vec<(String, String)> = hiddens(&step.body, "value=\"codes\"");
    form.retain(|(k, _)| k != "action");
    form.push(("action".into(), "codes".into()));
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (&**k, &**v)).collect();
    let codes = b.post("/account/backup/", &pairs);
    assert_eq!(codes.status, 200, "recovery codes: {}", codes.body);
    let code = codes
        .body
        .split("<code>")
        .nth(1)
        .and_then(|c| c.split("</code>").next())
        .unwrap_or_else(|| panic!("no codes shown: {}", codes.body))
        .trim()
        .to_string();
    let mut form = hiddens(&codes.body, "value=\"confirm\"");
    form.retain(|(k, _)| k != "action");
    form.push(("action".into(), "confirm".into()));
    form.push(("code".into(), code));
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (&**k, &**v)).collect();
    let done = b.post("/account/backup/", &pairs);
    assert_eq!(done.status, 303, "confirming a code: {}", done.body);
    let id = account_id(&site.db, KEY, email);
    assert_eq!(
        site.sql(&format!(
            "SELECT count(*) FROM engine_recovery_codes c JOIN engine_users u ON u.id = c.user_id \
             WHERE u.id = {id} AND c.confirmed_at IS NOT NULL"
        )),
        site.sql(&format!(
            "SELECT count(*) FROM engine_recovery_codes c JOIN engine_users u ON u.id = c.user_id \
             WHERE u.id = {id}"
        )),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn v009a_acceptance_walk() {
    let Some(mail) = Mailpit::from_env("v009a_acceptance_walk") else {
        return;
    };
    let Some(t) = TestDb::create("acceptance_v009a").await else {
        return;
    };
    let url = t.url.clone();
    tokio::task::spawn_blocking(move || walk(&url, &mail))
        .await
        .unwrap();
    t.cleanup().await;
}

fn walk(db: &str, mail: &Mailpit) {
    let root = tempfile::tempdir().unwrap();
    let site = make_site(root.path(), db, free_port());
    let (_server, port) = serve_on(
        site.port,
        db,
        &site.dir,
        &root.path().join("serve.log"),
        &[
            ("ENGINE_SECRET_KEY", KEY),
            ("ENGINE_SMTP_URL", &mail.smtp_url),
        ],
    );
    let first = Mailpit::address("first");
    let second = Mailpit::address("second");
    let editor = Mailpit::address("editor");
    for (email, name, role) in [
        (first.as_str(), "First", "super_admin"),
        (second.as_str(), "Second", "super_admin"),
        (editor.as_str(), "Edith", "editor"),
    ] {
        site.cli(
            &[
                "user", "create", "--email", email, "--name", name, "--role", role,
            ],
            None,
        );
    }

    // 1. The setup link, a passkey, then the backup step.
    let mut b = Browser::new(port);
    let r = b.sign_in(&first);
    assert_eq!(r.status, 303, "first sign-in: {}", r.body);
    through_door(&mut b, &site);
    let admin = site.admin();
    let gate = b.request("GET", "/admin/", None, &[("Host", &admin)]);
    assert_eq!(gate.status, 303, "{}", gate.body);
    assert!(
        gate.location().contains("/account/backup/"),
        "an administrator without a backup goes to the step: {}",
        gate.location()
    );
    backup_step(&mut b, &site, &first);

    // 2. The admin answers on its origin, through the door only.
    let home = b.request("GET", "/admin/", None, &[("Host", &admin)]);
    assert_eq!(
        home.status, 200,
        "the admin after the backup: {}",
        home.body
    );
    assert_eq!(
        b.get("/admin/").status,
        404,
        "the admin on the public origin"
    );
    let stranger = Browser::new(port).request("GET", "/admin/", None, &[("Host", &admin)]);
    assert_eq!(stranger.status, 421, "the admin without the door");

    // 3. A privileged role change waits for the second super-admin.
    let editor_id = account_id(&site.db, KEY, &editor);
    let page = b.request(
        "GET",
        &format!("/admin/users/{editor_id}/"),
        None,
        &[("Host", &admin)],
    );
    assert_eq!(page.status, 200, "{}", page.body);
    let mut form = hiddens(&page.body, "name=\"_version\"");
    form.extend([
        ("email".into(), editor.clone()),
        ("name".into(), "Edith".into()),
        ("active".into(), "true".into()),
        ("roles".into(), "admin".into()),
    ]);
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (&**k, &**v)).collect();
    let asked = b.post_with(
        &format!("/admin/users/{editor_id}/"),
        &pairs,
        &[("Host", &admin)],
    );
    assert_eq!(asked.status, 303, "the role request: {}", asked.body);
    let roles = || {
        site.sql(&format!(
            "SELECT coalesce(string_agg(role, ',' ORDER BY role), '') FROM engine_user_roles \
             WHERE user_id = {editor_id}"
        ))
    };
    assert_eq!(
        roles(),
        "editor",
        "a privileged change is never applied at once"
    );
    assert_eq!(
        site.sql(&format!(
            "SELECT count(*) FROM engine_role_requests WHERE user_id = {editor_id}"
        )),
        "1"
    );

    let mut b2 = Browser::new(port);
    assert_eq!(b2.sign_in(&second).status, 303);
    through_door(&mut b2, &site);
    let queue = b2.request("GET", "/admin/role-requests/", None, &[("Host", &admin)]);
    assert_eq!(queue.status, 303, "{}", queue.body);
    assert!(queue.location().contains("/account/backup/"));
    backup_step(&mut b2, &site, &second);
    let queue = b2.request("GET", "/admin/role-requests/", None, &[("Host", &admin)]);
    assert_eq!(queue.status, 200, "{}", queue.body);
    let approve = format!("/admin/role-requests/{editor_id}/approve/");
    let mut form = hiddens(&queue.body, &approve);
    if !form.iter().any(|(k, _)| k == "roles") {
        form.push(("roles".into(), "admin".into()));
    }
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (&**k, &**v)).collect();
    let ok = b2.post_with(&approve, &pairs, &[("Host", &admin)]);
    assert_eq!(ok.status, 303, "the approval: {}", ok.body);
    assert_eq!(roles(), "admin", "applied once the second approved");
    assert_eq!(
        site.sql(&format!(
            "SELECT count(*) FROM engine_role_requests WHERE user_id = {editor_id}"
        )),
        "0"
    );

    // 4. Notifications: the first administrator's second browser.
    let mut b3 = Browser::new(port);
    assert_eq!(b3.sign_in(&first).status, 303);
    let first_id = account_id(&site.db, KEY, &first);
    let kinds = site.sql(&format!(
        "SELECT coalesce(string_agg(DISTINCT n.kind, ','), '') FROM engine_notices n \
         JOIN engine_users u ON u.id = n.user_id WHERE u.id = {first_id}"
    ));
    assert!(kinds.contains("new_device"), "notices: {kinds}");
    let notices = b3.get("/account/notices/");
    assert_eq!(notices.status, 200, "{}", notices.body);

    // 5. A visitor's upload, handed out from the user-content origin only.
    let mut visitor = Browser::new(port);
    let page = visitor.get("/support/");
    assert_eq!(page.status, 200);
    let action = page
        .body
        .split("<form")
        .find(|f| f.contains("screenshot"))
        .and_then(|f| f.split("action=\"").nth(1))
        .and_then(|a| a.split('"').next())
        .expect("the support form's action")
        .to_string();
    let mut fields = hiddens(&page.body, "name=\"screenshot\"");
    fields.extend([
        ("name".into(), "Vera".into()),
        ("email".into(), Mailpit::address("vera")),
        ("topic".into(), "Bug".into()),
        ("priority".into(), "Normal".into()),
        ("message".into(), "The page shows the wrong total.".into()),
    ]);
    // The form's spam check wants a person's pace.
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let pairs: Vec<(&str, &str)> = fields.iter().map(|(k, v)| (&**k, &**v)).collect();
    let sent = visitor.multipart(&action, &pairs, &[("screenshot", "screen.png", &PNG)]);
    assert!(
        sent.status < 400,
        "the support form: {} {}",
        sent.status,
        sent.body
    );
    let id = site.sql("SELECT max(id) FROM engine_media WHERE private");
    assert_ne!(id, "", "the screenshot is a private file");
    // Uploads wait in quarantine until a scan or a moderator clears them.
    let held = |site: &Site| {
        site.sql(&format!(
            "SELECT quarantine IS NOT NULL FROM engine_media WHERE id = {id}"
        ))
    };
    assert_eq!(held(&site), "true", "a visitor's file starts held");
    let held_page = b.request(
        "GET",
        &format!("/admin/media/{id}/file"),
        None,
        &[("Host", &admin)],
    );
    assert_eq!(held_page.status, 409, "a held file is never handed out");
    let queue = b.request("GET", "/admin/moderation/", None, &[("Host", &admin)]);
    assert_eq!(queue.status, 200, "{}", queue.body);
    let release = format!("/admin/moderation/files/{id}/release/");
    let form = hiddens(&queue.body, &release);
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (&**k, &**v)).collect();
    let r = b.post_with(&release, &pairs, &[("Host", &admin)]);
    assert_eq!(r.status, 303, "the release: {}", r.body);
    assert_eq!(held(&site), "false");
    let file = b.request(
        "GET",
        &format!("/admin/media/{id}/file"),
        None,
        &[("Host", &admin)],
    );
    assert_eq!(file.status, 303, "{}", file.body);
    let link = file.location().to_string();
    let prefix = format!("http://{}", site.uc());
    let path = link
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("not a user-content link: {link}"));
    let got = Browser::new(port).request_bytes("GET", path, None, &[("Host", &site.uc())]);
    assert_eq!(got.status, 200, "the signed link");
    assert_eq!(got.header("content-type"), Some("image/png"));
    let public = Browser::new(port).request_bytes("GET", path, None, &[]);
    assert_ne!(public.status, 200, "a visitor's file on the public origin");
    let unsigned = path.split('?').next().unwrap();
    let r = Browser::new(port).request_bytes("GET", unsigned, None, &[("Host", &site.uc())]);
    assert_ne!(r.status, 200, "an unsigned user-content link");
}
