//! Accounts whose address and name are sealed (engine_auth::sealing):
//! every way in, one account per address under concurrent registrations, a
//! users database that shows no address or name, moving a site that stored
//! them plain (stopped, resumed, taken back), and a new index key while
//! nodes run. In two databases always, as the logins of a real site.
//!
//! Needs ENGINE_TEST_DATABASE_URL (skipped otherwise).
#![cfg(feature = "organisations")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use engine_auth::notify::MemoryNotifier;
use engine_auth::sealing::Step;
use engine_auth::signin::{LinkResult, reason};
use engine_auth::sitekey::SiteKey;
use engine_auth::{Auth, AuthConfig, AuthError, LoginResult, Stage, UserChanges};
use engine_db::testing::{SplitDb, exec_sql, query_i64, query_text};
use engine_db::{Db, Pools, migrate};
use engine_lifecycle::Actor;
use engine_lifecycle::keysource::Keyring;

const KEY: &str = "the site key of this test, 0123456789abcdef";
const NEXT: &str = "the next key of this test, 0123456789abcdef";
const PASSWORD: &str = "a long enough password";

fn migrations() -> Vec<migrate::Migration> {
    let mut all = engine_lifecycle::migrations();
    all.extend(engine_auth::migrations());
    all
}

async fn site(test: &str) -> Option<SplitDb> {
    let t = SplitDb::create(test).await?;
    t.migrate(&migrations()).await.unwrap();
    exec_sql(
        t.owners.users(),
        "UPDATE engine_auth_policy SET passwords = true",
    )
    .await
    .unwrap();
    Some(t)
}

fn node_with(pools: &Pools, key: Option<SiteKey>) -> (Auth, Arc<MemoryNotifier>) {
    let mut cfg = AuthConfig {
        admin_passkeys: 0,
        ..AuthConfig::from_site(None).unwrap()
    };
    cfg.keyring = Keyring::new(key.as_ref(), None).unwrap().map(Arc::new);
    cfg.site_key = key;
    let mail = Arc::new(MemoryNotifier::default());
    let url = "https://example.org";
    (
        Auth::new(pools.clone(), cfg, "Test", url, mail.clone()),
        mail,
    )
}

fn node(pools: &Pools, key: Option<&str>) -> Auth {
    node_with(pools, key.map(|k| SiteKey::from_text(k).unwrap())).0
}

async fn count(db: &Db, sql: &str) -> i64 {
    query_i64(db, sql).await.unwrap()
}

/// Everything in the users database, as a dump would have it.
async fn dump(t: &SplitDb) -> String {
    let db = t.owners.users();
    let tables = query_text(
        db,
        "SELECT string_agg(quote_ident(schemaname) || '.' || quote_ident(tablename), ' ')
         FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema')",
    )
    .await
    .unwrap();
    let mut out = String::new();
    for name in tables.split(' ') {
        let sql = format!("SELECT coalesce(string_agg(r::text, E'\\n'), '') FROM {name} r");
        out.push_str(&query_text(db, &sql).await.unwrap());
        out.push('\n');
    }
    out.to_lowercase()
}

async fn signs_in(a: &Auth, email: &str) -> Option<i64> {
    match a.login(email, PASSWORD, None).await.unwrap() {
        LoginResult::Ok(u) => Some(u.id),
        _ => None,
    }
}

fn silent(_: Step) -> anyhow::Result<()> {
    Ok(())
}

/// Accounts as the release before this one stored them, and what else held
/// an address.
async fn old_site(t: &SplitDb, n: i64) {
    let old = node(&t.pools, None);
    let ann = old
        .create_user(
            "ann@example.org",
            "Ann Smith",
            Some(PASSWORD),
            &[],
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let org = old.create_organisation(&ann, "Forge").await.unwrap();
    old.invite(org.id, &ann, "guest@example.org", None)
        .await
        .unwrap();
    old.login("ann@example.org", "wrong", None).await.unwrap();
    old.login("ghost@example.org", "wrong", None).await.unwrap();
    let sql = format!(
        "INSERT INTO engine_users (email, name, password_hash)
             SELECT 'u' || i || '@example.org', 'Person ' || i, '!' FROM generate_series(1, {n}) i;
         INSERT INTO engine_auth_holds (key, reason, created_at, until) VALUES
             ('email:held@example.org', 'account_failures', now(), now() + interval '10 minutes')"
    );
    exec_sql(t.pools.users(), &sql).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn every_way_in_and_nothing_to_read_in_the_database() {
    let Some(t) = site("sealed_ways").await else {
        return;
    };
    let (a, mail) = node_with(&t.pools, Some(SiteKey::from_text(KEY).unwrap()));
    let ann = a
        .create_user(
            " Ann@Example.org",
            "Ann Smith",
            Some(PASSWORD),
            &[],
            &Actor::system("test"),
        )
        .await
        .unwrap();
    assert_eq!(
        (ann.email.as_str(), ann.name.as_str()),
        ("ann@example.org", "Ann Smith")
    );
    // Another node, which has read nothing yet.
    let b = node(&t.pools, Some(KEY));
    // Password, in any case; a wrong one; an address without an account.
    assert_eq!(signs_in(&b, "ANN@example.org").await, Some(ann.id));
    for (who, pass) in [("ann@example.org", "wrong"), ("bob@example.org", PASSWORD)] {
        assert_eq!(
            b.login(who, pass, Some("192.0.2.1")).await.unwrap(),
            LoginResult::Invalid
        );
    }
    // A recovery code.
    let codes = a
        .new_recovery_codes(ann.id, &Actor::system("test"))
        .await
        .unwrap();
    assert!(a.confirm_recovery_code(ann.id, &codes[0]).await.unwrap());
    for (who, there) in [("bob@example.org", false), ("ann@example.org", true)] {
        let r = b.recovery_login(who, &codes[0], None).await.unwrap();
        assert_eq!(matches!(r, LoginResult::Ok(_)), there, "{who}");
    }
    // An emailed code and an emailed link.
    for by_link in [false, true] {
        let browser = engine_auth::secret::token();
        a.request_email_signin("ann@example.org", &browser, None)
            .await
            .unwrap();
        a.settle().await;
        let sent = mail.sent.lock().unwrap().pop().unwrap();
        assert_eq!(sent.to, "ann@example.org");
        let r = if by_link {
            let link = sent.data["link"].as_str().unwrap().to_string();
            let token = link.split_once("token=").unwrap().1.to_string();
            match a.email_link_login(Some(&browser), &token).await.unwrap() {
                LinkResult::Ok(r) => r,
                other => panic!("{other:?}"),
            }
        } else {
            let wrong = a.email_code_login(&browser, "1", None).await.unwrap();
            assert_eq!(wrong, LoginResult::Invalid);
            let code = sent.data["code"].as_str().unwrap().to_string();
            b.email_code_login(&browser, &code, None).await.unwrap()
        };
        assert!(matches!(r, LoginResult::Ok(u) if u.id == ann.id));
    }
    // A reset link; following it clears the failures counted by the address.
    a.login("ann@example.org", "wrong", None).await.unwrap();
    a.request_reset("Ann@example.org", None).await.unwrap();
    a.settle().await;
    let sent = mail.sent.lock().unwrap().pop().unwrap();
    let link = sent.data["link"].as_str().unwrap().to_string();
    let token = link.split_once("token=").unwrap().1;
    b.reset_password(token, PASSWORD).await.unwrap();
    let failures = "SELECT count(*) FROM engine_auth_events e
        JOIN engine_user_index i ON e.key = 'email:' || encode(i.hash, 'hex')
        WHERE e.kind = 'login_failure'";
    assert_eq!(count(t.pools.users(), failures).await, 0);
    // A pending one, for an address without an account too.
    for who in ["ann@example.org", "ghost@example.org"] {
        a.request_email_signin(who, &engine_auth::secret::token(), Some("192.0.2.7"))
            .await
            .unwrap();
    }
    // A passkey or a provider starts a session by the account's id.
    let token = b
        .start_session(
            ann.id,
            Stage::Full,
            engine_auth::SignedBy::Passkey,
            Some("192.0.2.1"),
            "Browser/1.0",
        )
        .await
        .unwrap();
    let s = b.session(&token).await.unwrap().unwrap();
    assert_eq!(s.user.email, "ann@example.org");
    // A hold, by failures on an address.
    for _ in 0..a.config().max_failures_per_account {
        a.login("held@example.org", "wrong", None).await.unwrap();
    }
    assert_eq!(
        b.login("held@example.org", "wrong", None).await.unwrap(),
        LoginResult::Limited
    );
    assert_eq!(
        b.account_hold("Held@example.org").await.unwrap().as_deref(),
        Some(reason::ACCOUNT_FAILURES)
    );
    // Organisations: an invitation is found by the address, replaced by a
    // second one, and accepted by that account only.
    let org = a.create_organisation(&ann, "Forge").await.unwrap();
    let max = a
        .create_user(
            "max@example.org",
            "Max Jones",
            None,
            &[],
            &Actor::system("test"),
        )
        .await
        .unwrap();
    for _ in 0..2 {
        a.invite(org.id, &ann, "Max@example.org", None)
            .await
            .unwrap();
    }
    a.invite(org.id, &ann, "guest@example.org", None)
        .await
        .unwrap();
    let e = a.invite(org.id, &ann, "ann@example.org", None).await;
    assert!(matches!(e, Err(AuthError::Invalid(_))), "a member already");
    let open = b.invitations(org.id).await.unwrap();
    let open: Vec<&str> = open.iter().map(|i| i.email.as_str()).collect();
    assert_eq!(open, ["guest@example.org", "max@example.org"]);
    let link = mail
        .sent
        .lock()
        .unwrap()
        .iter()
        .rfind(|m| m.to == "max@example.org" && m.template == "org_invitation")
        .map(|m| m.data["link"].as_str().unwrap().to_string())
        .unwrap();
    let token = link.split_once("token=").unwrap().1;
    let offer = b.invitation_offer(token).await.unwrap().unwrap();
    assert_eq!(offer.email, "max@example.org");
    assert!(b.accept_invitation(token, &ann).await.is_err());
    b.accept_invitation(token, &max).await.unwrap();
    // The owner, then by address.
    let members = b.members(org.id).await.unwrap();
    let members: Vec<&str> = members.iter().map(|m| m.email.as_str()).collect();
    assert_eq!(members, ["ann@example.org", "max@example.org"]);

    // A changed address: the old one is free, a taken one refused.
    let to = |email: &str| UserChanges {
        email: Some(email.into()),
        ..Default::default()
    };
    // No other account is an administrator: roles are not this test's.
    exec_sql(
        t.pools.users(),
        "INSERT INTO engine_user_roles (user_id, role) SELECT max(id), 'admin' FROM engine_users",
    )
    .await
    .unwrap();
    let max = b.user(max.id).await.unwrap().unwrap();
    let e = b
        .update_user(
            max.id,
            max.version,
            &to("ann@example.org"),
            None,
            &Actor::system("test"),
        )
        .await;
    assert!(matches!(e, Err(AuthError::Invalid(_))));
    let max = b
        .update_user(
            max.id,
            max.version,
            &to("maxine@example.org"),
            None,
            &Actor::system("test"),
        )
        .await
        .unwrap();
    assert_eq!(
        (max.email.as_str(), max.name.as_str()),
        ("maxine@example.org", "Max Jones")
    );
    assert!(a.user_by_email("max@example.org").await.unwrap().is_none());
    a.create_user("max@example.org", "", None, &[], &Actor::system("test"))
        .await
        .unwrap();
    // The list is by age, a page at a time.
    let page = a.users_after(0, 2).await.unwrap();
    assert_eq!(page.len(), 2);
    assert!(a.users_after(page[1].id, 2).await.unwrap().len() == 1);

    let all = dump(&t).await;
    assert!(all.contains("forge"), "the dump has the tables");
    for word in [
        "ann@",
        "max@",
        "maxine",
        "guest@",
        "held@",
        "ghost@",
        "bob@",
        "smith",
        "jones",
        "example.org\"",
    ] {
        assert!(!all.contains(word), "{word} is in the users database");
    }
    a.settle().await;
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_account_per_address_however_many_register_at_once() {
    let Some(t) = site("sealed_races").await else {
        return;
    };
    let (a, b, plain) = (
        node(&t.pools, Some(KEY)),
        node(&t.pools, Some(KEY)),
        node(&t.pools, None),
    );
    let race = async |nodes: [&Auth; 2], email: &'static str| {
        let tasks: Vec<_> = (0..8)
            .map(|i| {
                let n = nodes[i % 2].clone();
                tokio::spawn(async move {
                    n.create_user(email, "", None, &[], &Actor::system("test"))
                        .await
                })
            })
            .collect();
        let mut made = 0;
        for x in tasks {
            match x.await.unwrap() {
                Ok(_) => made += 1,
                Err(AuthError::Invalid(e)) => assert_eq!(e[0].0, "email"),
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(made, 1, "{email}");
    };
    // Before the move, with a node of the release before among them.
    plain
        .create_user("first@example.org", "", None, &[], &Actor::system("test"))
        .await
        .unwrap();
    race([&a, &plain], "mixed@example.org").await;
    a.move_accounts(&Actor::cli(None), false, &mut silent)
        .await
        .unwrap();
    // After it: only the index keeps them apart.
    race([&a, &b], "sealed@example.org").await;
    let db = t.pools.users();
    assert_eq!(count(db, "SELECT count(*) FROM engine_users").await, 3);
    assert_eq!(count(db, "SELECT count(*) FROM engine_user_index").await, 3);
    // A key-less node is told, not given a second kind of account.
    let e = plain
        .create_user("x@example.org", "", None, &[], &Actor::system("test"))
        .await;
    assert!(e.is_err());
    assert!(plain.check_sealing().await.is_err());
    b.check_sealing().await.unwrap();
    t.cleanup().await;

    // The very first accounts of a site, all at once.
    let Some(t) = site("sealed_first").await else {
        return;
    };
    race(
        [&node(&t.pools, Some(KEY)), &node(&t.pools, Some(KEY))],
        "one@example.org",
    )
    .await;
    let sealed = "SELECT count(*) FROM engine_account_sealing WHERE sealed";
    assert_eq!(count(t.pools.users(), sealed).await, 1);
    t.cleanup().await;
}

/// Stops at the first step `stop` names.
fn until(stop: fn(&Step) -> bool) -> impl FnMut(Step) -> anyhow::Result<()> {
    move |s| {
        anyhow::ensure!(!stop(&s), "stopped here");
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_goes_on_where_it_stopped() {
    let Some(t) = site("sealed_move").await else {
        return;
    };
    old_site(&t, 450).await;
    let db = t.pools.users();
    let (a, b) = (node(&t.pools, Some(KEY)), node(&t.pools, Some(KEY)));
    let me = Actor::cli(None);
    let ann = signs_in(&b, "ann@example.org").await.expect("before");

    let sealed = "SELECT count(*) FROM engine_users WHERE email_sealed IS NOT NULL";
    let e = a
        .move_accounts(&me, false, &mut until(|s| matches!(s, Step::Sealed(_))))
        .await;
    assert!(format!("{:#}", e.unwrap_err()).contains("stopped here"));
    assert_eq!(count(db, sealed).await, 200, "one batch");
    assert_eq!(signs_in(&b, "ann@example.org").await, Some(ann));

    // The release before changes an address meanwhile: the copy goes.
    let old = "UPDATE engine_users SET email = 'moved1@example.org', version = version + 1
        WHERE email = 'u1@example.org'";
    exec_sql(db, old).await.unwrap();
    assert_eq!(count(db, sealed).await, 199);
    assert!(b.user_by_email("u1@example.org").await.unwrap().is_none());
    assert!(
        b.user_by_email("moved1@example.org")
            .await
            .unwrap()
            .is_some()
    );

    // Two at once, stopped right after the switch and while clearing.
    let (x, y) = tokio::join!(
        async {
            a.move_accounts(&me, false, &mut until(|s| *s == Step::Switched))
                .await
        },
        async {
            b.move_accounts(&me, false, &mut until(|s| matches!(s, Step::Cleared(_))))
                .await
        },
    );
    assert!(x.is_err() || y.is_err());
    assert_eq!(signs_in(&b, "ann@example.org").await, Some(ann));
    // The release before can't write a plain address any more.
    for sql in [
        "INSERT INTO engine_users (email, password_hash) VALUES ('late@example.org', '!')",
        "UPDATE engine_users SET email = 'late@example.org' WHERE id = (SELECT max(id) FROM engine_users)",
        "UPDATE engine_users SET name = 'Late' WHERE id = (SELECT max(id) FROM engine_users)",
        "INSERT INTO engine_org_invitations (token_hash, org_id, email, role, created_at, expires_at)
         SELECT '\\x00', id, 'late@example.org', 'member', now(), now() FROM engine_organisations",
    ] {
        let e = exec_sql(db, sql).await;
        assert!(e.is_err(), "{sql}");
    }

    a.move_accounts(&me, false, &mut silent).await.unwrap();
    // Again: nothing left to do.
    a.move_accounts(&me, false, &mut silent).await.unwrap();
    assert_eq!(
        count(
            db,
            "SELECT count(*) FROM engine_users WHERE email IS NOT NULL OR name <> ''"
        )
        .await,
        0
    );
    assert_eq!(count(db, "SELECT count(*) FROM engine_users").await, 451);
    let all = dump(&t).await;
    for word in ["@example", "smith", "person 7"] {
        assert!(!all.contains(word), "{word} is still there");
    }
    assert_eq!(signs_in(&b, "ann@example.org").await, Some(ann));
    let u = b
        .user_by_email("moved1@example.org")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(u.name, "Person 1");
    // The hold and the invitation came along.
    assert!(b.account_hold("held@example.org").await.unwrap().is_some());
    let ann = b.user(ann).await.unwrap().unwrap();
    let org = b.organisations_of(ann.id).await.unwrap()[0].organisation.id;
    assert_eq!(
        b.invitations(org).await.unwrap()[0].email,
        "guest@example.org"
    );
    t.cleanup().await;
}

fn down_steps() -> (&'static str, &'static str) {
    let down = |s: &'static str| s.split_once("-- migrate:down").unwrap().1;
    (
        down(include_str!(
            "../migrations/postgres/orgs_0005_sealed_invitations.sql"
        )),
        down(include_str!(
            "../migrations/postgres/0015_sealed_accounts.sql"
        )),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn going_back_before_and_after_the_plain_values_are_cleared() {
    let me = Actor::cli(None);
    let plain = "SELECT string_agg(email || '=' || name, ' ' ORDER BY id) FROM engine_users";
    let want = "ann@example.org=Ann Smith u1@example.org=Person 1 u2@example.org=Person 2";
    let (orgs_down, down) = down_steps();
    for moved in [false, true] {
        let Some(t) = site(if moved { "sealed_back" } else { "sealed_undo" }).await else {
            return;
        };
        old_site(&t, 2).await;
        let (db, owner) = (t.pools.users(), t.owners.users());
        let a = node(&t.pools, Some(KEY));
        a.move_accounts(&me, !moved, &mut silent).await.unwrap();
        if moved {
            for sql in [orgs_down, down] {
                let e = exec_sql(owner, sql).await.unwrap_err();
                assert!(format!("{e:#}").contains("--back"), "{e:#}");
            }
            a.move_accounts_back(&me, &mut silent).await.unwrap();
            assert!(signs_in(&a, "ann@example.org").await.is_some());
        } else {
            // The plain values are still written beside the sealed ones.
            assert_eq!(query_text(db, plain).await.unwrap(), want);
        }
        // Newest first, as a rollback goes.
        let newer = include_str!("../migrations/postgres/orgs_0006_person_rows.sql");
        let (_, newer) = newer.split_once("-- migrate:down").unwrap();
        exec_sql(owner, newer).await.unwrap();
        exec_sql(owner, orgs_down).await.unwrap();
        exec_sql(owner, down).await.unwrap();
        assert_eq!(query_text(db, plain).await.unwrap(), want);
        let guest = "SELECT email FROM engine_org_invitations";
        assert_eq!(query_text(owner, guest).await.unwrap(), "guest@example.org");
        t.cleanup().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_index_key_while_nodes_run() {
    let Some(t) = site("sealed_reindex").await else {
        return;
    };
    old_site(&t, 250).await;
    let db = t.pools.users();
    let (a, b) = (node(&t.pools, Some(KEY)), node(&t.pools, Some(KEY)));
    let me = Actor::cli(None);
    a.move_accounts(&me, false, &mut silent).await.unwrap();
    let held = a.user_by_email("u9@example.org").await.unwrap().unwrap();
    for _ in 0..=a.config().max_failures_per_account {
        a.login("u9@example.org", "wrong", None).await.unwrap();
    }
    assert!(b.account_hold(&held.email).await.unwrap().is_some());

    let hashes = "SELECT encode(hash, 'hex') FROM engine_user_index
        WHERE user_id = (SELECT min(id) FROM engine_users) ORDER BY index_key DESC LIMIT 1";
    let before = query_text(db, hashes).await.unwrap();
    // Sign-ins and new accounts go on throughout, on the other node.
    let stop = Arc::new(AtomicBool::new(false));
    let traffic = tokio::spawn({
        let (b, stop) = (b.clone(), stop.clone());
        async move {
            let mut n = 0;
            while !stop.load(Ordering::Relaxed) {
                n += 1;
                let email = format!("new{n}@example.org");
                b.create_user(&email, "", None, &[], &Actor::system("test"))
                    .await
                    .unwrap();
                assert!(b.user_by_email(&email).await.unwrap().is_some(), "{email}");
                assert!(
                    b.user_by_email("ann@example.org").await.unwrap().is_some(),
                    "round {n}"
                );
                let e = b
                    .create_user("ann@example.org", "", None, &[], &Actor::system("test"))
                    .await;
                assert!(matches!(e, Err(AuthError::Invalid(_))), "round {n}");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            n
        }
    });
    let e = a
        .reindex(&me, &mut until(|s| matches!(s, Step::Indexed(_))))
        .await;
    assert!(format!("{:#}", e.unwrap_err()).contains("stopped here"));
    let keys = "SELECT count(*) FROM engine_index_keys";
    assert_eq!(count(db, keys).await, 2);
    a.reindex(&me, &mut silent).await.unwrap();
    stop.store(true, Ordering::Relaxed);
    let made = traffic.await.unwrap();

    assert_eq!(count(db, keys).await, 1, "the old key is gone");
    assert_ne!(query_text(db, hashes).await.unwrap(), before);
    assert_eq!(
        count(db, "SELECT count(*) FROM engine_user_index").await,
        251 + made
    );
    assert!(signs_in(&b, "ann@example.org").await.is_some());
    assert!(
        b.account_hold(&held.email).await.unwrap().is_some(),
        "an account's hold stays"
    );
    let ann = b.user_by_email("ann@example.org").await.unwrap().unwrap();
    let org = b.organisations_of(ann.id).await.unwrap()[0].organisation.id;
    assert_eq!(
        b.invitations(org).await.unwrap()[0].email,
        "guest@example.org"
    );

    // A new site key wraps the index key again; the addresses' hashes stay.
    let now = query_text(db, hashes).await.unwrap();
    let k = |t| SiteKey::from_text(t).unwrap();
    let (both, _) = node_with(&t.pools, Some(k(NEXT).with_previous(&k(KEY))));
    both.rotate_keys(&me, |_| Ok(())).await.unwrap();
    let c = node(&t.pools, Some(NEXT));
    c.check_sealing().await.unwrap();
    assert!(signs_in(&c, "ann@example.org").await.is_some());
    assert_eq!(query_text(db, hashes).await.unwrap(), now);
    assert!(node(&t.pools, Some(KEY)).check_sealing().await.is_err());
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_does_not_open_keeps_nobody_out() {
    let Some(t) = site("sealed_away").await else {
        return;
    };
    let a = node(&t.pools, Some(KEY));
    let ann = a
        .create_user(
            "ann@example.org",
            "Ann Smith",
            Some(PASSWORD),
            &[],
            &Actor::system("test"),
        )
        .await
        .unwrap();
    // As when the key service is away: the data key can't be had.
    exec_sql(
        t.pools.users(),
        "UPDATE engine_user_keys SET key_id = 'transit:gone/site:v1'",
    )
    .await
    .unwrap();
    let token = a
        .start_session(
            ann.id,
            Stage::Full,
            engine_auth::SignedBy::Passkey,
            None,
            "Browser/1.0",
        )
        .await
        .unwrap();
    let u = a.session(&token).await.unwrap().unwrap().user;
    assert_eq!(u.display_name(), format!("account {}", ann.id));
    assert!(u.address().is_err(), "nothing is sent there");
    // What needs the address fails, and nothing of it is overwritten.
    let ch = UserChanges {
        name: Some("Ann".into()),
        ..Default::default()
    };
    assert!(
        a.update_user(u.id, u.version, &ch, None, &Actor::system("test"))
            .await
            .is_err()
    );
    assert_eq!(signs_in(&a, "ann@example.org").await, Some(ann.id));
    t.cleanup().await;
}
