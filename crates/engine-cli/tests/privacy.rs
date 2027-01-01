//! What is held about one person (docs: "Privacy"): every table is in the
//! register, an export holds the person's data and nobody else's, an
//! erasure leaves what must be left and says so, one that stopped half way
//! is finished by the next run, and a restore's erasures are done again.
//! With one database and with two, as the request logins (row security
//! binds those).
//!
//! Needs `--all-features` and ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(
    feature = "admin",
    feature = "jobs",
    feature = "forms",
    feature = "mail",
    feature = "payments",
    feature = "workflow",
    feature = "organisations",
    feature = "oauth",
    feature = "saml"
))]

use std::sync::{Arc, Mutex};

use engine_auth::privacy::{Erased, Exported, Keep, Person, Report};
use engine_auth::sitekey::SiteKey;
use engine_auth::{Auth, AuthConfig, LogNotifier, SignedBy, Stage};
use engine_db::privacy::{Erase, Part};
use engine_db::testing::{SplitDb, TestDb, exec_sql, query_i64, query_text};
use engine_db::{Db, Pools};
use engine_lifecycle::Actor;
use engine_lifecycle::keysource::Keyring;

const KEY: &str = "a site key for the privacy tests, 0123456789";
const ADA: &str = "ada@example.org";
const BOB: &str = "bob@example.org";

fn auth(pools: &Pools) -> Auth {
    let mut cfg = AuthConfig::from_site(None).unwrap();
    let key = SiteKey::from_text(KEY).unwrap();
    cfg.keyring = Keyring::new(Some(&key), None).unwrap().map(Arc::new);
    cfg.site_key = Some(key);
    Auth::new(
        pools.clone(),
        cfg,
        "Test",
        "http://localhost",
        Arc::new(LogNotifier),
    )
}

/// The databases of one test: the owners' pools and the request logins'.
#[allow(clippy::large_enum_variant)]
enum Dbs {
    One(TestDb),
    Two(SplitDb),
}

struct Site {
    dbs: Dbs,
    owners: Pools,
    auth: Auth,
    parts: Vec<Part>,
    ada: i64,
    bob: i64,
    root: i64,
}

async fn exec(db: &Db, sql: &str) {
    exec_sql(db, sql)
        .await
        .unwrap_or_else(|e| panic!("{e:#}\n{sql}"));
}

async fn n(db: &Db, sql: &str) -> i64 {
    query_i64(db, sql)
        .await
        .unwrap_or_else(|e| panic!("{e:#}\n{sql}"))
}

impl Site {
    async fn new(test: &str, two: bool) -> Option<Site> {
        let (migrations, parts) = engine_cli::personal_data_register();
        let (dbs, owners, app) = if two {
            let t = SplitDb::create(test).await?;
            t.migrate(&migrations).await.unwrap();
            let (o, a) = (t.owners.clone(), t.pools.clone());
            (Dbs::Two(t), o, a)
        } else {
            let mut t = TestDb::create(test).await?;
            t.migrate(&migrations).await.unwrap();
            let app = t.request_pools().await.unwrap();
            (Dbs::One(t), Pools::one(Db::clone(&app.site)), app)
        };
        let owners = match &dbs {
            Dbs::One(t) => t.pools(),
            Dbs::Two(_) => owners,
        };
        let auth = auth(&app);
        let who = async |email: &str, role: &str| {
            auth.create_user(
                email,
                "Name",
                None,
                &[role.to_string()],
                &Actor::system("test"),
            )
            .await
            .unwrap()
            .id
        };
        let root = who("root@example.org", "super_admin").await;
        let ada = who(ADA, "editor").await;
        let bob = who(BOB, "editor").await;
        let s = Site {
            dbs,
            owners,
            auth,
            parts,
            ada,
            bob,
            root,
        };
        s.fill().await;
        Some(s)
    }

    /// Rows about Ada, and beside each one of Bob's.
    async fn fill(&self) {
        let (site, users) = (&self.owners.site, self.owners.users());
        for (id, email) in [(self.ada, ADA), (self.bob, BOB)] {
            self.auth
                .start_session(
                    id,
                    Stage::Full,
                    SignedBy::Email,
                    Some("192.0.2.7"),
                    "Browser",
                )
                .await
                .unwrap();
            let public = format!("ord_{id:0>22}");
            for sql in [
                format!(
                    "INSERT INTO engine_form_submissions (form, data, user_id) VALUES
                     ('contact', '{{\"email\": \"other@example.org\"}}', {id}),
                     ('contact', '{{\"email\": \"{email}\", \"message\": \"by {id}\"}}', NULL),
                     ('held', '{{\"email\": \"{email}\"}}', NULL)"
                ),
                // Given with the account and without, one of them on the
                // held form, and a withdrawal Ada recorded for Bob.
                format!(
                    "INSERT INTO engine_consents (subject, purpose, state, wording, form, user_id, at) VALUES
                     ('other{id}@example.org', 'news', 'given', 'Words for {id}', 'contact', {id}, now()),
                     ('{email}', 'news', 'not_given', 'Words for {id}', 'contact', NULL, now()),
                     ('{email}', 'news', 'given', 'Words for {id}', 'held', NULL, now())"
                ),
                format!(
                    "INSERT INTO engine_consents (subject, purpose, state, form, recorded_by, at) VALUES
                     ('{BOB}', 'news', 'withdrawn', 'contact', '{email}', now())"
                ),
                format!(
                    "INSERT INTO engine_revisions (content_type, item_id, version, op, data, author)
                     VALUES ('note', {id}, 1, 'create', '{{}}', '{email} (api)')"
                ),
                format!(
                    "INSERT INTO engine_jobs (kind, payload) VALUES
                     ('mail.send', '{{\"to\": \"{email}\", \"text\": \"secret link {id}\"}}')"
                ),
                format!(
                    "INSERT INTO engine_mail_inbound (source, envelope_from, recipient, from_header, size, raw)
                     VALUES ('smtp', '', 'in@example.org', 'Name <{email}>', 3, 'abc')"
                ),
                format!(
                    "INSERT INTO engine_mail_suppressions (address, reason) VALUES ('{email}', 'complaint')"
                ),
                format!("INSERT INTO engine_cart_lines (user_id, product, quantity) VALUES ({id}, 'p', 1)"),
                format!(
                    "INSERT INTO engine_workflow_comment (item_type, item_id, user_id, body)
                     VALUES ('note', 1, {id}, 'comment by {id}')"
                ),
                format!(
                    "INSERT INTO engine_orders (public_id, user_id, status, currency, total, provider, idempotency_key)
                     VALUES ('{public}', {id}, 'paid', 'EUR', 500, 'fake', '{public}')"
                ),
            ] {
                exec(site, &sql).await;
            }
            exec(
                users,
                &format!(
                    "INSERT INTO engine_api_tokens (user_id, name, token_hash, prefix, created_at)
                     VALUES ({id}, 'laptop', sha256('{id}'), 'hw_{id}', now())"
                ),
            )
            .await;
        }
        exec(
            site,
            "INSERT INTO engine_legal_holds (name, reason, kind, target_type, set_by)
             VALUES ('case', 'court', 'form', 'held', 'root@example.org')",
        )
        .await;
        // Bob's organisation invited Ada: found by the address's hash alone.
        let index = self.auth.user_keys().index().await.unwrap();
        let hash: String = index.hashes(ADA)[0]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        exec(
            users,
            &format!(
                "WITH o AS (INSERT INTO engine_organisations
                         (name, created_by, created_at, updated_at)
                     VALUES ('Org', {0}, now(), now()) RETURNING id)
                 INSERT INTO engine_org_invitations
                     (token_hash, org_id, email_sealed, email_index, role, invited_by,
                      created_at, expires_at)
                 SELECT sha256('t'), id, 'v2:x', decode('{hash}', 'hex'), 'member', {0}, now(), now() + interval '1 day' FROM o",
                self.bob
            ),
        )
        .await;
    }

    async fn person(&self, id: i64) -> Person {
        self.auth.person(id).await.unwrap().unwrap()
    }

    async fn erase(&self, p: &Person) -> Result<Report, Report> {
        self.auth
            .erase_person(&self.parts, p, None, None, &Actor::cli(None), None)
            .await
            .unwrap()
    }

    /// Queue a request and run its job once.
    async fn request(&self, kind: &str, id: i64) -> i64 {
        let p = self.person(id).await;
        let actor = Actor::cli(None);
        self.auth
            .privacy_ask(kind, &p, Some(self.root), false, &actor)
            .await
            .unwrap()
            .unwrap()
    }

    async fn run(&self, id: i64, keep: Option<&Keep>) -> anyhow::Result<()> {
        let zip = |e: &[Exported]| Ok(format!("{} files", e.len()).into_bytes());
        self.auth.privacy_run(id, &self.parts, zip, keep).await
    }

    async fn done(self) {
        self.auth.db().close().await;
        self.auth.site().close().await;
        match self.dbs {
            Dbs::One(t) => t.cleanup().await,
            Dbs::Two(t) => t.cleanup().await,
        }
    }
}

fn line<'a>(r: &'a Report, what: &str) -> &'a engine_auth::privacy::Line {
    r.lines
        .iter()
        .find(|l| l.what == what)
        .unwrap_or_else(|| panic!("no line {what}: {r:#?}"))
}

/// A migration that adds a table has to say what it holds about people.
#[tokio::test(flavor = "multi_thread")]
async fn every_table_is_registered() {
    let Some(s) = Site::new("privacy_register", true).await else {
        return;
    };
    let missing = s.auth.unregistered(&s.parts).await.unwrap();
    assert!(
        missing.is_empty(),
        "tables in no register of personal data: {missing:?}. Add each to its crate's \
         `privacy_part.rs`: under `personal` if a row can be about a person, else under `none`"
    );
    // What a register says goes with the account does: a cascading key or
    // the site's `engine_user_ref`.
    for p in s.parts.iter().flat_map(|p| p.personal) {
        let db = if p.users {
            s.owners.users()
        } else {
            &s.owners.site
        };
        let there = format!(
            "SELECT count(*) FROM pg_tables WHERE tablename = '{}'",
            p.table
        );
        assert_eq!(
            n(db, &there).await,
            1,
            "{} is not in that database",
            p.table
        );
        let (key, word) = match p.erase {
            Erase::WithAccount => ('c', "delete"),
            Erase::UnlinkWithAccount => ('n', "set null"),
            _ => continue,
        };
        if p.table == "engine_users" || p.table == "engine_oauth_tokens" {
            continue;
        }
        let sql = format!(
            "SELECT (SELECT count(*) FROM pg_constraint WHERE conrelid = '{0}'::regclass
                 AND contype = 'f' AND confdeltype = '{key}')
             + (SELECT count(*) FROM pg_description WHERE objoid = '{0}'::regclass
                 AND description = 'engine_users: {word}')",
            p.table
        );
        assert!(
            n(db, &sql).await > 0,
            "{} ({}) says {word}",
            p.table,
            p.what
        );
    }
    // And the check itself notices a new one.
    exec(&s.owners.site, "CREATE TABLE engine_new_thing (id bigint)").await;
    assert_eq!(
        s.auth.unregistered(&s.parts).await.unwrap(),
        ["engine_new_thing"]
    );
    s.done().await;
}

async fn export_and_erase(s: Site) {
    let ada = s.person(s.ada).await;
    let (site, users) = (&s.owners.site, s.owners.users());

    // The export: hers, nobody else's, no secret.
    let all = s.auth.personal_export(&s.parts, &ada).await.unwrap();
    let text =
        serde_json::to_string(&all.iter().map(|e| (&e.file, &e.rows)).collect::<Vec<_>>()).unwrap();
    for has in [
        ADA,
        "laptop",
        "192.0.2.7",
        &format!("comment by {}", s.ada),
        &format!("Words for {}", s.ada),
        &format!("by {}", s.ada),
        "orders.json",
        "org-invitations.json",
        "mail-inbound.json",
    ] {
        assert!(text.contains(has), "no {has} in {text}");
    }
    let bob_said = format!("by {}\"", s.bob);
    let bob_read = format!("Words for {}", s.bob);
    for not in [
        BOB,
        &bob_said,
        &bob_read,
        "secret link",
        "token_hash",
        "v2:",
        "\\\\x",
        "root@example.org",
    ] {
        assert!(!text.contains(not), "{not} in {text}");
    }

    // The dry run changes nothing and names what is kept, and why.
    let plan = s.auth.erasure_plan(&s.parts, &ada).await.unwrap();
    assert!(plan.stops.is_empty(), "{plan:#?}");
    let subs = line(&plan, "Form submissions");
    assert_eq!((subs.rows, subs.held), (2, 1), "{subs:?}");
    let consents = line(&plan, "Consent records");
    assert_eq!((consents.rows, consents.held), (2, 1), "{consents:?}");
    assert_eq!(line(&plan, "Orders").action, "unlink");
    assert!(line(&plan, "Orders").why.contains("accounting"));
    assert_eq!(
        line(&plan, "Mail stopped by a complaint or by hand").action,
        "keep"
    );
    assert_eq!(plan, s.auth.erasure_plan(&s.parts, &ada).await.unwrap());

    let audit = n(site, "SELECT coalesce(max(id), 0) FROM engine_audit").await;
    let report = s.erase(&ada).await.unwrap();
    assert!(report.stops.is_empty(), "{report:#?}");
    assert_eq!(line(&report, "Form submissions").held, 1);

    // Hers is gone, with the data key; the held submission stands.
    let id = s.ada;
    for (db, table, find) in [
        (users, "engine_users", format!("id = {id}")),
        (users, "engine_user_keys", format!("user_id = {id}")),
        (users, "engine_sessions", format!("user_id = {id}")),
        (users, "engine_api_tokens", format!("user_id = {id}")),
        (users, "engine_org_invitations", "true".into()),
        (users, "engine_outbox", "true".into()),
        (site, "engine_cart_lines", format!("user_id = {id}")),
        (site, "engine_jobs", format!("payload::text LIKE '%{ADA}%'")),
        (
            site,
            "engine_mail_inbound",
            format!("from_header LIKE '%{ADA}%'"),
        ),
        (site, "engine_revisions", format!("author LIKE '%{ADA}%'")),
        (site, "engine_orders", format!("user_id = {id}")),
        (site, "engine_workflow_comment", format!("user_id = {id}")),
    ] {
        let q = format!("SELECT count(*) FROM {table} WHERE {find}");
        assert_eq!(n(db, &q).await, 0, "{table}");
    }
    let left = "SELECT string_agg(form, ',') FROM engine_form_submissions
        WHERE data::text LIKE '%ada@%'";
    assert_eq!(query_text(site, left).await.unwrap(), "held");
    let left = format!(
        "SELECT string_agg(form, ',') FROM engine_consents
         WHERE subject = '{ADA}' OR user_id = {id} OR recorded_by = '{ADA}'"
    );
    assert_eq!(query_text(site, &left).await.unwrap(), "held");
    let bobs = format!(
        "SELECT count(*) FROM engine_consents WHERE subject = '{BOB}' OR user_id = {}",
        s.bob
    );
    assert_eq!(n(site, &bobs).await, 5);
    // Kept without her: the order, the comment, the version. Bob's stand.
    for q in [
        "SELECT count(*) FROM engine_orders",
        "SELECT count(*) FROM engine_workflow_comment",
        "SELECT count(*) FROM engine_revisions",
    ] {
        assert_eq!(n(site, q).await, 2, "{q}");
    }
    let bobs =
        format!("SELECT count(*) FROM engine_form_submissions WHERE data::text LIKE '%{BOB}%'");
    assert_eq!(n(site, &bobs).await, 2);
    assert_eq!(n(site, "SELECT count(*) FROM engine_jobs").await, 1);

    // Its own rows in the audit log name the number, not the address.
    let rows = format!("SELECT count(*) FROM engine_audit WHERE id > {audit}");
    let own = format!("{rows} AND action = 'privacy.erase' AND object_id = '{id}'");
    assert_eq!(n(site, &own).await, 1);
    // How many consents went, and nothing about whose.
    let counted = format!("{own} AND changes ->> 'consents' = '2'");
    assert_eq!(n(site, &counted).await, 1);
    let named = format!("{rows} AND to_jsonb(engine_audit)::text LIKE '%ada@%'");
    assert_eq!(n(site, &named).await, 0);
    let list = serde_json::to_string(&s.auth.erased().await.unwrap()).unwrap();
    assert!(
        list.contains(&format!("\"account_id\":{id}")) && !list.contains("ada@"),
        "{list}"
    );

    // The last super-administrator stays.
    let refused = s.erase(&s.person(s.root).await).await.unwrap_err();
    assert!(
        refused.stops[0].contains("last super-administrator"),
        "{refused:#?}"
    );
    assert!(s.auth.user(s.root).await.unwrap().unwrap().active);
    s.done().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn export_and_erase_in_one_database() {
    if let Some(s) = Site::new("privacy_one", false).await {
        export_and_erase(s).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn export_and_erase_in_two_databases() {
    if let Some(s) = Site::new("privacy_two", true).await {
        export_and_erase(s).await;
    }
}

/// Break one step after the other: every failed run leaves an erasure that
/// the next one goes on with, also when the account is gone already.
#[tokio::test(flavor = "multi_thread")]
async fn an_erasure_that_stopped_is_finished_by_the_next_run() {
    let Some(s) = Site::new("privacy_half", true).await else {
        return;
    };
    let site = &s.owners.site;
    exec(
        site,
        "CREATE FUNCTION stop_here() RETURNS trigger LANGUAGE plpgsql
             AS $$ BEGIN RAISE EXCEPTION 'pulled the plug'; END $$",
    )
    .await;
    let kept: Arc<Mutex<Vec<Erased>>> = Arc::default();
    let k = kept.clone();
    let keep: Keep = Arc::new(move |e| {
        k.lock().unwrap().push(e);
        Box::pin(async { Ok(()) })
    });
    let id = s.request("erase", s.ada).await;
    let gone = format!("SELECT count(*) FROM engine_users WHERE id = {}", s.ada);
    // engine_mail_inbound: before the account goes. engine_cart_lines: the
    // site's part, after it.
    for (table, accounts) in [("engine_mail_inbound", 1), ("engine_cart_lines", 0)] {
        exec(
            site,
            &format!(
                "CREATE TRIGGER stop_here BEFORE DELETE ON {table}
                 FOR EACH ROW EXECUTE FUNCTION stop_here()"
            ),
        )
        .await;
        let e = format!("{:#}", s.run(id, Some(&keep)).await.unwrap_err());
        assert!(e.contains("pulled the plug"), "{e}");
        let r = s.auth.privacy_request(id).await.unwrap().unwrap();
        assert_eq!(r.status, "failed");
        assert_eq!(n(s.owners.users(), &gone).await, accounts, "{table}");
        if accounts == 1 {
            // Blocked and signed out meanwhile.
            assert!(!s.auth.user(s.ada).await.unwrap().unwrap().active);
        }
        exec(site, &format!("DROP TRIGGER stop_here ON {table}")).await;
    }
    s.run(id, Some(&keep)).await.unwrap();
    let r = s.auth.privacy_request(id).await.unwrap().unwrap();
    assert_eq!(r.status, "done");
    // The report counts from the first run's plan, and the address is gone.
    let report = r.report().unwrap();
    assert!(report.stops.is_empty(), "{report:#?}");
    assert_eq!(line(&report, "Form submissions").rows, 2);
    assert_eq!(n(site, "SELECT count(*) FROM engine_cart_lines").await, 1);
    let named = "SELECT count(*) FROM engine_privacy_requests r WHERE address IS NOT NULL
        OR to_jsonb(r)::text LIKE '%ada@%'";
    assert_eq!(n(site, named).await, 0);
    // One entry on the list, however many runs.
    let keys: std::collections::HashSet<String> =
        kept.lock().unwrap().iter().map(|e| e.key.clone()).collect();
    assert_eq!((keys.len(), s.auth.erased().await.unwrap().len()), (1, 1));
    // The job again changes nothing.
    s.run(id, Some(&keep)).await.unwrap();

    // No copy beside the backups, no erasure.
    let id = s.request("erase", s.bob).await;
    let no: Keep = Arc::new(|_| Box::pin(async { anyhow::bail!("bucket away") }));
    let e = format!("{:#}", s.run(id, Some(&no)).await.unwrap_err());
    assert!(e.contains("nothing was erased"), "{e}");
    assert!(s.auth.user(s.bob).await.unwrap().unwrap().active);
    s.done().await;
}

/// An export is sealed at rest, is deleted when its time is up, and a
/// person can ask for a few of their own.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_is_kept_for_a_day() {
    let Some(s) = Site::new("privacy_export", false).await else {
        return;
    };
    let id = s.request("export", s.ada).await;
    s.run(id, None).await.unwrap();
    let file = s.auth.privacy_file(id).await.unwrap().unwrap();
    assert!(file.ends_with(b" files"));
    let plain = "SELECT count(*) FROM engine_privacy_requests
        WHERE position('files'::bytea IN file) > 0";
    assert_eq!(n(&s.owners.site, plain).await, 0);
    exec(
        &s.owners.site,
        "UPDATE engine_privacy_requests SET expires_at = now()",
    )
    .await;
    assert!(s.auth.privacy_file(id).await.unwrap().is_none());
    assert!(s.auth.privacy_request(id).await.unwrap().is_none());
    assert_eq!(s.auth.privacy_prune().await.unwrap(), 1);

    let (p, actor) = (s.person(s.ada).await, Actor::cli(None));
    for n in 0..4 {
        let asked = s.auth.privacy_ask("export", &p, Some(s.ada), true, &actor);
        assert_eq!(asked.await.unwrap().is_some(), n < 3, "{n}");
    }
    s.done().await;
}

/// After a restore the erased are back: the list erases them again, by
/// number and by the hash of an address, and leaves whoever came later.
#[tokio::test(flavor = "multi_thread")]
async fn a_restores_erasures_are_done_again() {
    let Some(s) = Site::new("privacy_restore", true).await else {
        return;
    };
    let (site, users) = (&s.owners.site, s.owners.users());
    let guest = "guest@example.org";
    let submit = |days: i32| {
        format!(
            "INSERT INTO engine_form_submissions (form, data, created_at)
             VALUES ('contact', '{{\"email\": \"{guest}\"}}', now() + interval '{days} days')"
        )
    };
    exec(site, &submit(-1)).await;
    s.erase(&s.auth.person_by_address(guest).await.unwrap())
        .await
        .unwrap();
    s.erase(&s.person(s.ada).await).await.unwrap();
    s.erase(&s.person(s.bob).await).await.unwrap();
    let list = s.auth.erased().await.unwrap();
    assert_eq!(list.len(), 3);

    // The restored rows: Ada's account as it was. Bob's number belongs to
    // somebody who came after the restore, the guest wrote again.
    exec(site, "DELETE FROM engine_erased").await;
    let role = ["editor".to_string()];
    let actor = Actor::system("test");
    let back = s.auth.create_user(ADA, "", None, &role, &actor);
    let back = back.await.unwrap().id;
    let new = s
        .auth
        .create_user("new@example.org", "", None, &role, &actor);
    let new = new.await.unwrap().id;
    for sql in [
        format!("UPDATE engine_users SET created_at = now() - interval '1 day' WHERE id = {back}"),
        format!("UPDATE engine_users SET created_at = now() + interval '1 day' WHERE id = {new}"),
    ] {
        exec(users, &sql).await;
    }
    exec(site, &submit(-1)).await;
    exec(site, &submit(1)).await;
    let mut list = list;
    for e in &mut list {
        if e.account_id == Some(s.bob) {
            e.account_id = Some(new);
        }
    }
    let actor = Actor::cli(None);
    let r = s
        .auth
        .reapply_erasures(&s.parts, &list, &actor)
        .await
        .unwrap();
    assert_eq!(
        (r.erased, r.unknown_key, r.failed.len()),
        (2, 0, 0),
        "{r:?}"
    );
    assert!(s.auth.user(back).await.unwrap().is_none());
    assert!(s.auth.user(new).await.unwrap().is_some());
    let left =
        format!("SELECT count(*) FROM engine_form_submissions WHERE data::text LIKE '%{guest}%'");
    assert_eq!(n(site, &left).await, 1);
    // The list is in the database again; a second run finds nobody.
    assert_eq!(s.auth.erased().await.unwrap().len(), 3);
    let r = s
        .auth
        .reapply_erasures(&s.parts, &list, &actor)
        .await
        .unwrap();
    assert_eq!(r.erased, 0, "{r:?}");
    s.done().await;
}
