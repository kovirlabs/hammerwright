//! The role set and privileged role changes (g2a, R14/R15), and fresh
//! credential checks (R17). Needs ENGINE_TEST_DATABASE_URL; skipped
//! otherwise.
#![cfg(feature = "roles")]

use std::sync::Arc;

use engine_auth::notify::MemoryNotifier;
use engine_auth::roles::RoleChange;
use engine_auth::webauthn::softkey::SoftKey;
use engine_auth::{Action, Auth, AuthConfig, AuthError, LoginResult, Proof, Session, Stage, User};
use engine_db::testing::TestDb;
use engine_lifecycle::Actor;

const ORIGIN: &str = "http://localhost:4400";

async fn setup(name: &str) -> Option<(TestDb, Auth)> {
    let mut t = TestDb::create(name).await?;
    t.migrate(&engine_lifecycle::migrations()).await.unwrap();
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let app = t.request_pools().await.unwrap();
    let auth = Auth::new(
        app,
        AuthConfig::default(),
        "Test",
        ORIGIN,
        Arc::new(MemoryNotifier::default()),
    );
    Some((t, auth))
}

async fn user(auth: &Auth, email: &str, roles: &[&str]) -> User {
    let roles: Vec<String> = roles.iter().map(|r| r.to_string()).collect();
    auth.create_user(email, "", None, &roles, &Actor::system("test"))
        .await
        .unwrap()
}

async fn key(auth: &Auth, u: &User) -> SoftKey {
    let mut k = SoftKey::new();
    let opts = auth.passkey_creation_options(u).await.unwrap();
    auth.add_passkey(u, &k.create(&opts, ORIGIN), "", &Actor::system("test"))
        .await
        .unwrap();
    k
}

async fn session(auth: &Auth, u: &User) -> (String, Session) {
    let token = auth
        .start_session(
            u.id,
            Stage::Full,
            engine_auth::SignedBy::Passkey,
            None,
            "test",
        )
        .await
        .unwrap();
    let s = auth.session(&token).await.unwrap().unwrap();
    (token, s)
}

async fn reread(auth: &Auth, token: &str) -> Session {
    auth.session(token).await.unwrap().unwrap()
}

async fn assert_with(auth: &Auth, u: &User, k: &mut SoftKey) -> String {
    let opts = auth.confirm_options(u.id).await.unwrap();
    k.get(&opts, ORIGIN)
}

fn actor(u: &User) -> Actor {
    Actor::admin(&u.email, "test".into())
}

fn roles_of(u: &User) -> Vec<String> {
    u.roles.clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn role_set_and_privileged_changes() {
    let Some((t, auth)) = setup("auth_role_changes").await else {
        return;
    };
    let names: Vec<String> = auth
        .roles()
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    for n in [
        "super_admin",
        "admin",
        "developer",
        "editor",
        "contributor",
        "member",
    ] {
        assert!(names.contains(&n.to_string()), "{n} in {names:?}");
    }
    // Privileged roles cannot be edited.
    let r = auth.role("admin").await.unwrap().unwrap();
    assert!(
        auth.update_role(
            "admin",
            r.version,
            "X",
            &Default::default(),
            &engine_auth::Access::full(),
            &engine_lifecycle::Actor::console()
        )
        .await
        .is_err()
    );

    let sup = user(&auth, "sup@example.org", &["super_admin"]).await;
    let mut k1 = key(&auth, &sup).await;
    let mut k2 = key(&auth, &sup).await;
    let sup = auth.user(sup.id).await.unwrap().unwrap();
    let acc = auth.access(&sup).await.unwrap();
    assert!(acc.is_super_admin() && !acc.can("page", Action::View));
    let ed = user(&auth, "ed@example.org", &["editor"]).await;
    assert!(auth.access(&ed).await.unwrap().can("page", Action::Publish));

    // A single super-admin: the change waits for a second credential.
    let (tok, s) = session(&auth, &sup).await;
    assert!(
        auth.is_privileged_change(ed.id, &["admin".into()])
            .await
            .unwrap()
    );
    assert!(
        !auth
            .is_privileged_change(ed.id, &["contributor".into()])
            .await
            .unwrap()
    );
    let c = auth
        .request_role_change(&s, ed.id, &["admin".into()])
        .await
        .unwrap();
    assert_eq!(c, RoleChange::SecondCredential);
    // The sign-in itself names no credential: re-check with passkey 1.
    let cred = assert_with(&auth, &sup, &mut k1).await;
    let r = auth
        .confirm_role_change(&s, ed.id, Proof::Passkey(&cred), None, &actor(&sup))
        .await;
    assert!(matches!(r, Err(AuthError::Invalid(_))), "{r:?}");
    let cred = assert_with(&auth, &sup, &mut k1).await;
    assert!(auth.recheck(&s, Proof::Passkey(&cred), None).await.unwrap());
    let s = reread(&auth, &tok).await;
    // The same passkey twice is not two credentials.
    let cred = assert_with(&auth, &sup, &mut k1).await;
    let r = auth
        .confirm_role_change(&s, ed.id, Proof::Passkey(&cred), None, &actor(&sup))
        .await;
    assert!(matches!(r, Err(AuthError::Invalid(_))), "{r:?}");
    let ed_now = auth.user(ed.id).await.unwrap().unwrap();
    assert_eq!(roles_of(&ed_now), ["editor"]);
    // A second passkey is.
    let cred = assert_with(&auth, &sup, &mut k2).await;
    let c = auth
        .confirm_role_change(&s, ed.id, Proof::Passkey(&cred), None, &actor(&sup))
        .await
        .unwrap();
    assert_eq!(c, RoleChange::Applied);
    let ed = auth.user(ed.id).await.unwrap().unwrap();
    assert_eq!(roles_of(&ed), ["admin"]);
    assert!(!auth.access(&ed).await.unwrap().can("page", Action::View));

    // Two super-admins: a change waits for the other one.
    let sup2 = user(&auth, "sup2@example.org", &["super_admin"]).await;
    let dev = user(&auth, "dev@example.org", &[]).await;
    let c = auth
        .request_role_change(&s, dev.id, &["developer".into()])
        .await
        .unwrap();
    assert_eq!(c, RoleChange::Waiting);
    assert_eq!(auth.role_requests().await.unwrap().len(), 1);
    // Not by the one who asked.
    assert!(
        auth.approve_role_change(&s, dev.id, &["developer".into()], &actor(&sup))
            .await
            .is_err()
    );
    // An administrator (not super) may approve a developer change.
    let (_, s_admin) = session(&auth, &ed).await;
    // Only the change the approver was shown: a request replaced after
    // the page was read (here: shown none, asked for developer) is not
    // approved, and stays waiting.
    let r = auth
        .approve_role_change(&s_admin, dev.id, &[], &actor(&ed))
        .await;
    assert!(matches!(r, Err(AuthError::Invalid(_))), "{r:?}");
    assert!(roles_of(&auth.user(dev.id).await.unwrap().unwrap()).is_empty());
    assert_eq!(auth.role_requests().await.unwrap().len(), 1);
    let c = auth
        .approve_role_change(&s_admin, dev.id, &["developer".into()], &actor(&ed))
        .await
        .unwrap();
    assert_eq!(c, RoleChange::Applied);
    assert_eq!(
        roles_of(&auth.user(dev.id).await.unwrap().unwrap()),
        ["developer"]
    );
    // An administrator cannot ask for administrator roles.
    let r = auth
        .request_role_change(&s_admin, dev.id, &["admin".into()])
        .await;
    assert!(matches!(r, Err(AuthError::Invalid(_))), "{r:?}");
    // The last super-admin is never removed.
    let (_, s2) = session(&auth, &sup2).await;
    auth.request_role_change(&s2, sup.id, &["admin".into()])
        .await
        .unwrap();
    auth.approve_role_change(&s_admin, sup.id, &["admin".into()], &actor(&ed))
        .await
        .unwrap_err();
    drop(auth);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rechecks_and_publish_policy() {
    let Some((t, auth)) = setup("auth_recheck").await else {
        return;
    };
    let ed = user(&auth, "ed@example.org", &["editor"]).await;
    let (tok, s) = session(&auth, &ed).await;
    assert!(s.checked_within(1));
    assert!(auth.may_publish_now(&s).await.unwrap());
    assert_eq!(auth.publish_recheck_minutes().await.unwrap(), 240);
    let sup = user(&auth, "sup@example.org", &["super_admin"]).await;
    assert!(
        auth.set_publish_recheck_minutes(5, &actor(&sup))
            .await
            .is_err()
    );
    auth.set_publish_recheck_minutes(15, &actor(&sup))
        .await
        .unwrap();
    assert_eq!(auth.publish_recheck_minutes().await.unwrap(), 15);
    // A recovery code re-checks once; a wrong one never.
    let codes = auth
        .new_recovery_codes(ed.id, &Actor::system("test"))
        .await
        .unwrap();
    assert!(!auth.recheck(&s, Proof::Code("nope"), None).await.unwrap());
    assert!(
        auth.recheck(&s, Proof::Code(&codes[0]), None)
            .await
            .unwrap()
    );
    assert!(
        !auth
            .recheck(&s, Proof::Code(&codes[0]), None)
            .await
            .unwrap()
    );
    let s = reread(&auth, &tok).await;
    assert_eq!(s.checked_with.as_deref(), Some("code"));
    drop(auth);
    t.cleanup().await;
}

/// D039: one role per account. Every pair is refused (privileged,
/// content and mixed); an account from before holds several, keeps only
/// its lowest role's rights and chooses one (audited, admins alerted).
#[tokio::test(flavor = "multi_thread")]
async fn one_role_per_account() {
    let Some((t, auth)) = setup("auth_one_role").await else {
        return;
    };
    let all = [
        "super_admin",
        "admin",
        "developer",
        "editor",
        "contributor",
        "member",
    ];
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            let r = auth
                .create_user(
                    &format!("{a}-{b}@example.org"),
                    "",
                    None,
                    &[a.to_string(), b.to_string()],
                    &Actor::system("test"),
                )
                .await;
            match r {
                Err(AuthError::Invalid(e)) => {
                    assert!(
                        format!("{e:?}").contains(engine_auth::roles::ONE_ROLE),
                        "{e:?}"
                    )
                }
                other => panic!("{a}+{b}: {other:?}"),
            }
        }
    }
    let sup = user(&auth, "sup@example.org", &["super_admin"]).await;
    key(&auth, &sup).await;
    let sup = auth.user(sup.id).await.unwrap().unwrap();
    // A second role on an existing account is refused the same way.
    let ed = user(&auth, "ed@example.org", &["editor"]).await;
    let (_, s) = session(&auth, &sup).await;
    let r = auth
        .request_role_change(&s, ed.id, &["editor".into(), "contributor".into()])
        .await;
    assert!(matches!(r, Err(AuthError::Invalid(_))), "{r:?}");

    // Upgrade: an account holding editor and developer from before.
    let old = user(&auth, "old@example.org", &["editor"]).await;
    engine_db::sql::query("INSERT INTO engine_user_roles (user_id, role) VALUES ($1, 'developer')")
        .bind(old.id)
        .execute(t.users())
        .await
        .unwrap();
    engine_db::sql::query(include_str!(
        "../migrations/postgres/roles_0004_one_role.sql"
    ))
    .execute(t.users())
    .await
    .unwrap();
    let mut ko = key(&auth, &old).await;
    let old = auth.user(old.id).await.unwrap().unwrap();
    let acc = auth.access(&old).await.unwrap();
    assert!(acc.role_choice_due);
    assert_eq!(acc.role_choices, ["developer", "editor"]);
    // Until it chooses: the lowest role only (editor, not developer).
    assert!(!acc.can_develop() && !acc.is_privileged());
    assert!(acc.can("page", Action::Publish));
    // Single-role accounts are not asked.
    assert!(!auth.access(&sup).await.unwrap().role_choice_due);
    assert!(!auth.access(&ed).await.unwrap().role_choice_due);

    let (tok, s) = session(&auth, &old).await;
    let cred = assert_with(&auth, &old, &mut ko).await;
    assert!(auth.recheck(&s, Proof::Passkey(&cred), None).await.unwrap());
    let s = reread(&auth, &tok).await;
    let r = auth.choose_role(&s, "admin", &actor(&old)).await;
    assert!(matches!(r, Err(AuthError::Invalid(_))), "not held: {r:?}");
    let before = auth.alerts_after(0, 100).await.unwrap().len();
    auth.choose_role(&s, "developer", &actor(&old))
        .await
        .unwrap();
    let old = auth.user(old.id).await.unwrap().unwrap();
    assert_eq!(roles_of(&old), ["developer"]);
    let acc = auth.access(&old).await.unwrap();
    assert!(!acc.role_choice_due && acc.can_develop() && !acc.can_operate());
    let alerts = auth.alerts_after(0, 100).await.unwrap();
    assert_eq!(alerts.len(), before + 1);
    assert_eq!(alerts.last().unwrap().kind, "role_chosen");
    let audited: i64 = engine_db::sql::query(
        "SELECT count(*) FROM engine_audit WHERE object_type = 'user_roles' AND note = 'chosen on upgrade'",
    )
    .scalar(&t.db)
    .await
    .unwrap();
    assert_eq!(audited, 1);
    drop(auth);
    t.cleanup().await;
}

/// The database of the table `sql` names: the audit log is the site's.
fn holds<'a>(t: &'a TestDb, sql: &str) -> &'a engine_db::Db {
    if sql.contains("engine_audit") {
        &t.db
    } else {
        t.users()
    }
}

async fn count(t: &TestDb, sql: &'static str) -> i64 {
    engine_db::sql::query(sql)
        .scalar(holds(t, sql))
        .await
        .unwrap()
}

async fn exec(t: &TestDb, sql: &'static str) {
    engine_db::sql::query(sql)
        .execute(holds(t, sql))
        .await
        .unwrap();
}

/// The session of `u`, re-checked just now with its passkey `k`.
async fn checked(auth: &Auth, u: &User, k: &mut SoftKey) -> (String, Session) {
    let (tok, s) = session(auth, u).await;
    let cred = assert_with(auth, u, k).await;
    assert!(auth.recheck(&s, Proof::Passkey(&cred), None).await.unwrap());
    let s = reread(auth, &tok).await;
    (tok, s)
}

async fn with_code(
    auth: &Auth,
    s: &Session,
    of: &User,
    code: &str,
    ip: Option<&str>,
) -> Result<RoleChange, AuthError> {
    auth.confirm_role_change(s, of.id, Proof::HostCode(code), ip, &actor(&s.user))
        .await
}

fn refused<T: std::fmt::Debug>(r: Result<T, AuthError>, with: &str) {
    match r {
        Err(AuthError::Invalid(e)) if format!("{e:?}").contains(with) => {}
        other => panic!("expected a refusal with `{with}`: {other:?}"),
    }
}

/// D019: a code from the host shell is a single administrator's second
/// credential, for one waiting change only.
#[tokio::test(flavor = "multi_thread")]
async fn host_code_confirms_one_change() {
    let Some((t, auth)) = setup("auth_host_code").await else {
        return;
    };
    let cli = Actor::cli(Some("operator".into()));
    let sup = user(&auth, "sup@example.org", &["super_admin"]).await;
    let mut k = key(&auth, &sup).await;
    let sup = auth.user(sup.id).await.unwrap().unwrap();
    let ed = user(&auth, "ed@example.org", &["editor"]).await;
    let other = user(&auth, "other@example.org", &["editor"]).await;
    let dev = || vec!["developer".to_string()];

    // Nothing waiting: no code.
    let r = auth.issue_host_code(&sup, ed.id, &cli).await;
    assert!(matches!(r, Err(AuthError::NotFound)));
    let (_, s) = checked(&auth, &sup, &mut k).await;
    let c = auth.request_role_change(&s, ed.id, &dev()).await.unwrap();
    assert_eq!(c, RoleChange::SecondCredential);
    // Only for the account that asked.
    let r = auth.issue_host_code(&other, ed.id, &cli).await;
    refused(r.map(|c| c.roles), "someone else");

    // Good path: issued, audited, alerted, stored as a hash only.
    let h = auth.issue_host_code(&sup, ed.id, &cli).await.unwrap();
    assert_eq!((h.from, h.roles), (vec!["editor".to_string()], dev()));
    let stored: Vec<u8> = engine_db::sql::query("SELECT host_code_hash FROM engine_role_requests")
        .scalar(t.users())
        .await
        .unwrap();
    assert_eq!(stored.len(), 32);
    let code = h.code;
    // It is no credential of the account: not for a re-check (typed as
    // either kind), not as a recovery code, and trying doesn't use it up.
    for p in [Proof::HostCode(&code), Proof::Code(&code)] {
        assert!(!auth.recheck(&s, p, None).await.unwrap());
    }
    let r = auth
        .confirm_role_change(&s, ed.id, Proof::Code(&code), None, &actor(&sup))
        .await;
    refused(r, "not accepted");
    assert!(!matches!(
        auth.recovery_login("sup@example.org", &code, None)
            .await
            .unwrap(),
        LoginResult::Ok(_)
    ));
    // A wrong code counts against the address.
    let ip = Some("192.0.2.7");
    refused(
        with_code(&auth, &s, &ed, "AAAA-BBBB-CCCC-DDDD", ip).await,
        "not accepted",
    );
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM engine_auth_events WHERE key = 'ip:192.0.2.7'"
        )
        .await,
        1
    );
    // Over the limit even the right code is refused, and stays unused.
    for _ in 1..AuthConfig::default().max_failures_per_address {
        let _ = with_code(&auth, &s, &ed, "AAAA-BBBB-CCCC-DDDD", ip).await;
    }
    refused(with_code(&auth, &s, &ed, &code, ip).await, "not accepted");
    // Typed loosely, from another address.
    let typed = code.to_lowercase().replace('-', " ");
    let c = with_code(&auth, &s, &ed, &typed, Some("192.0.2.8"))
        .await
        .unwrap();
    assert_eq!(c, RoleChange::Applied);
    assert_eq!(roles_of(&auth.user(ed.id).await.unwrap().unwrap()), dev());
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'role_code' \
             AND actor_kind = 'cli' AND action = 'create'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'user_roles' \
             AND note = 'confirmed with a passkey and a host-shell code'"
        )
        .await,
        1
    );
    let alerts = auth.alerts_after(0, 100).await.unwrap();
    let what: Vec<_> = alerts
        .iter()
        .filter(|a| a.kind == "break_glass")
        .map(|a| a.detail["what"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(what, ["role_code_issued", "role_code_used"]);
    assert!(!format!("{alerts:?}").contains(&code));

    // Replay: gone with the request, and no use for a new, equal one.
    let r = with_code(&auth, &s, &ed, &code, None).await;
    assert!(matches!(r, Err(AuthError::NotFound)), "{r:?}");
    auth.request_role_change(&s, ed.id, &["editor".into()])
        .await
        .unwrap();
    refused(with_code(&auth, &s, &ed, &code, None).await, "not accepted");

    // Another waiting change doesn't take this one's code.
    let code = auth.issue_host_code(&sup, ed.id, &cli).await.unwrap().code;
    auth.request_role_change(&s, other.id, &dev())
        .await
        .unwrap();
    refused(
        with_code(&auth, &s, &other, &code, None).await,
        "not accepted",
    );
    // Nor does a newer code leave the older one working.
    let newer = auth.issue_host_code(&sup, ed.id, &cli).await.unwrap().code;
    refused(with_code(&auth, &s, &ed, &code, None).await, "not accepted");
    // Changed roles, then the same roles asked for again: worthless.
    auth.request_role_change(&s, ed.id, &["admin".into()])
        .await
        .unwrap();
    refused(
        with_code(&auth, &s, &ed, &newer, None).await,
        "not accepted",
    );
    auth.request_role_change(&s, ed.id, &["editor".into()])
        .await
        .unwrap();
    refused(
        with_code(&auth, &s, &ed, &newer, None).await,
        "not accepted",
    );

    // Expired.
    let code = auth.issue_host_code(&sup, ed.id, &cli).await.unwrap().code;
    exec(
        &t,
        "UPDATE engine_role_requests SET host_code_expires_at = now() - interval '1 second' \
         WHERE host_code_hash IS NOT NULL",
    )
    .await;
    refused(with_code(&auth, &s, &ed, &code, None).await, "not accepted");
    assert_eq!(roles_of(&auth.user(ed.id).await.unwrap().unwrap()), dev());
    drop(auth);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn host_code_needs_a_passkey_and_a_single_administrator() {
    let Some((t, auth)) = setup("auth_host_code_rules").await else {
        return;
    };
    let cli = Actor::cli(Some("operator".into()));
    let sup = user(&auth, "sup@example.org", &["super_admin"]).await;
    let mut k = key(&auth, &sup).await;
    let sup = auth.user(sup.id).await.unwrap().unwrap();
    let ed = user(&auth, "ed@example.org", &["editor"]).await;
    let dev = ["developer".to_string()];
    let (tok, s) = checked(&auth, &sup, &mut k).await;
    auth.request_role_change(&s, ed.id, &dev).await.unwrap();
    let code = auth.issue_host_code(&sup, ed.id, &cli).await.unwrap().code;

    // After a recovery code (or a bare sign-in) it is refused, unused.
    let codes = auth
        .new_recovery_codes(sup.id, &Actor::system("test"))
        .await
        .unwrap();
    assert!(
        auth.recheck(&s, Proof::Code(&codes[0]), None)
            .await
            .unwrap()
    );
    let by_code = reread(&auth, &tok).await;
    refused(
        with_code(&auth, &by_code, &ed, &code, None).await,
        "passkey",
    );
    let (_, bare) = session(&auth, &sup).await;
    assert!(with_code(&auth, &bare, &ed, &code, None).await.is_err());

    // A second administrator who could approve: neither issued nor taken.
    let sup2 = user(&auth, "sup2@example.org", &["super_admin"]).await;
    refused(
        with_code(&auth, &s, &ed, &code, None).await,
        "another administrator",
    );
    let r = auth.issue_host_code(&sup, ed.id, &cli).await;
    refused(r.map(|c| c.roles), "another administrator");
    assert_eq!(
        roles_of(&auth.user(ed.id).await.unwrap().unwrap()),
        ["editor"]
    );
    engine_db::sql::query("UPDATE engine_users SET active = false WHERE id = $1")
        .bind(sup2.id)
        .execute(t.users())
        .await
        .unwrap();

    // Alone again: of parallel posts of the one code, one wins.
    let code = auth.issue_host_code(&sup, ed.id, &cli).await.unwrap().code;
    let tries: Vec<_> = (0..6)
        .map(|_| {
            let (auth, s, ed, code) = (auth.clone(), s.clone(), ed.clone(), code.clone());
            tokio::spawn(async move { with_code(&auth, &s, &ed, &code, None).await })
        })
        .collect();
    let mut won = 0;
    for h in tries {
        won += usize::from(h.await.unwrap().is_ok());
    }
    assert_eq!(won, 1);
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'user_roles'"
        )
        .await,
        1
    );
    drop(auth);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_privileged_role_needs_a_session_begun_with_a_passkey() {
    use engine_auth::SignedBy;
    use engine_auth::policy::ProviderStep;
    use engine_db::testing::exec_sql;

    let Some((t, auth)) = setup("auth_passkey_step").await else {
        return;
    };
    let root = user(&auth, "root@example.org", &["super_admin"]).await;
    let mut root_key = key(&auth, &root).await;
    let ed = user(&auth, "ed@example.org", &["editor"]).await;
    let step = async |id: i64| {
        let u = auth.user(id).await.unwrap().unwrap();
        auth.provider_step(&u).await.unwrap()
    };
    let full = ProviderStep::Session(Stage::Full);
    assert_eq!(step(ed.id).await, full);
    let set = async |role: &str| {
        let id = ed.id;
        let q = format!("UPDATE engine_user_roles SET role = '{role}' WHERE user_id = {id}");
        exec_sql(t.users(), &q).await.unwrap();
    };
    let start = async |stage, by| {
        auth.start_session(ed.id, stage, by, None, "test")
            .await
            .unwrap()
    };
    let other = start(Stage::Full, SignedBy::Other).await;
    let passkey = start(Stage::Full, SignedBy::Passkey).await;
    for role in ["super_admin", "admin", "developer"] {
        set(role).await;
        assert_eq!(step(ed.id).await, ProviderStep::NoPasskey, "{role}");
        assert!(auth.session(&other).await.unwrap().is_none(), "{role}");
        assert!(auth.session(&passkey).await.unwrap().is_some(), "{role}");
    }
    let mut ed_key = key(&auth, &ed).await;
    let owes = ProviderStep::Session(Stage::Passkey);
    assert_eq!(step(ed.id).await, owes);

    // The half session: never a fresh check, and it takes only its own
    // challenge, answered by its own account.
    let half = start(Stage::Passkey, SignedBy::Other).await;
    let s = reread(&auth, &half).await;
    assert!(!s.is_full() && !s.checked_within(60));
    let finish = async |answer: String| {
        auth.finish_passkey_step(&s, Proof::Passkey(&answer), None)
            .await
            .unwrap()
    };
    let confirm = assert_with(&auth, &ed, &mut ed_key).await;
    assert_eq!(finish(confirm).await, LoginResult::Invalid);
    let opts = auth.passkey_step_options(&s).await.unwrap();
    let theirs = root_key.get(&opts, ORIGIN);
    assert_eq!(finish(theirs).await, LoginResult::Invalid);
    let opts = auth.passkey_step_options(&s).await.unwrap();
    let own = ed_key.get(&opts, ORIGIN);
    assert!(matches!(finish(own.clone()).await, LoginResult::Ok(u) if u.id == ed.id));
    assert_eq!(finish(own).await, LoginResult::Invalid, "used once");
    // The step's challenge is no re-check either.
    let opts = auth.passkey_step_options(&s).await.unwrap();
    let answer = ed_key.get(&opts, ORIGIN);
    let checked = auth
        .check_credential(ed.id, Proof::Passkey(&answer), None)
        .await
        .unwrap();
    assert_eq!(checked, None);

    // A re-check with a credential made since the session began (a passkey
    // or a recovery code) proves no more than its sign-in did; one with an
    // older credential proves it, so the session may carry the role.
    set("editor").await;
    let recheck = async |token: &str, proof: Proof<'_>| {
        let s = reread(&auth, token).await;
        assert!(auth.recheck(&s, proof, None).await.unwrap());
        assert!(reread(&auth, token).await.checked_within(1));
    };
    let answer = assert_with(&auth, &ed, &mut ed_key).await;
    recheck(&other, Proof::Passkey(&answer)).await;
    let codes = auth
        .new_recovery_codes(ed.id, &Actor::system("test"))
        .await
        .unwrap();
    recheck(&other, Proof::Code(&codes[0])).await;
    let later = start(Stage::Full, SignedBy::Other).await;
    let answer = assert_with(&auth, &ed, &mut ed_key).await;
    recheck(&later, Proof::Passkey(&answer)).await;
    let by_code = start(Stage::Full, SignedBy::Other).await;
    recheck(&by_code, Proof::Code(&codes[1])).await;
    set("admin").await;
    assert!(auth.session(&other).await.unwrap().is_none());
    assert!(auth.session(&later).await.unwrap().is_some());
    assert!(auth.session(&by_code).await.unwrap().is_some());

    // A stage this release doesn't know is not signed in.
    exec_sql(
        t.users(),
        "ALTER TABLE engine_sessions DROP CONSTRAINT engine_sessions_stage_check;
         UPDATE engine_sessions SET stage = 'later'",
    )
    .await
    .unwrap();
    assert!(auth.session(&passkey).await.unwrap().is_none());
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_passkey_stage_can_be_undone() {
    use engine_auth::SignedBy;
    use engine_db::testing::query_i64;

    let Some((t, auth)) = setup("auth_passkey_down").await else {
        return;
    };
    let ed = user(&auth, "ed@example.org", &["editor"]).await;
    for (stage, by) in [
        (Stage::Full, SignedBy::Passkey),
        (Stage::Full, SignedBy::Other),
        (Stage::Totp, SignedBy::Other),
        (Stage::Passkey, SignedBy::Other),
    ] {
        auth.start_session(ed.id, stage, by, None, "test")
            .await
            .unwrap();
    }
    let half = auth
        .start_session(ed.id, Stage::Passkey, SignedBy::Other, None, "test")
        .await
        .unwrap();
    let s = reread(&auth, &half).await;
    let _ = auth.passkey_step_options(&s).await;
    let sql = include_str!("../migrations/postgres/0016_passkey_step.sql");
    let (up, down) = sql.split_once("-- migrate:down").unwrap();
    for sql in [down, up] {
        engine_db::testing::exec_sql(t.users(), sql).await.unwrap();
    }
    // Left: the full session begun with a passkey, and the TOTP one.
    let left = query_i64(t.users(), "SELECT count(*) FROM engine_sessions").await;
    assert_eq!(left.unwrap(), 2);
    t.cleanup().await;
}

const PW: &str = "a long enough password 1";

/// An account that held `roles` before one role per account (D039), so it
/// still has to choose one.
async fn undecided<const N: usize>(t: &TestDb, auth: &Auth, email: &str, roles: [&str; N]) -> User {
    let first = [roles[0].to_string()];
    let u = auth
        .create_user(email, "", Some(PW), &first, &Actor::system("test"))
        .await
        .unwrap();
    for role in &roles[1..] {
        let q = format!(
            "INSERT INTO engine_user_roles (user_id, role) VALUES ({}, '{role}')",
            u.id
        );
        engine_db::testing::exec_sql(t.users(), &q).await.unwrap();
    }
    engine_db::testing::exec_sql(
        t.users(),
        include_str!("../migrations/postgres/roles_0004_one_role.sql"),
    )
    .await
    .unwrap();
    auth.user(u.id).await.unwrap().unwrap()
}

/// A privileged role among those to choose from counts as held for every
/// way to sign in (D056, D012, D009).
#[tokio::test(flavor = "multi_thread")]
async fn a_privileged_choice_needs_a_passkey_at_every_sign_in() {
    use engine_auth::SignedBy;
    use engine_auth::policy::ProviderStep;

    let Some((t, auth)) = setup("auth_choice_signin").await else {
        return;
    };
    let shell = Actor::cli(None);
    auth.set_passwords(true, true, &shell).await.unwrap();
    let full = ProviderStep::Session(Stage::Full);
    let owes = ProviderStep::Session(Stage::Passkey);
    // (roles held, whether one is privileged)
    for (i, (roles, privileged)) in [
        (["editor", "super_admin"], true),
        (["editor", "admin"], true),
        (["member", "developer"], true),
        (["editor", "contributor"], false),
    ]
    .into_iter()
    .enumerate()
    {
        let email = format!("two{i}@example.org");
        let u = undecided(&t, &auth, &email, roles).await;
        let acc = auth.access(&u).await.unwrap();
        assert!(acc.role_choice_due && !acc.is_privileged(), "{roles:?}");
        for with_key in [false, true] {
            let what = format!("{roles:?}, passkey: {with_key}");
            if with_key {
                key(&auth, &u).await;
            }
            let u = auth.user(u.id).await.unwrap().unwrap();
            let step = auth.provider_step(&u).await.unwrap();
            let want = match (privileged, with_key) {
                (true, true) => owes,
                (true, false) => ProviderStep::NoPasskey,
                (false, _) => full,
            };
            assert_eq!(step, want, "provider: {what}");
            let r = auth.login(&email, PW, None).await.unwrap();
            assert_eq!(matches!(r, LoginResult::Ok(_)), !privileged, "{what}");
            assert_eq!(auth.may_use_password(&u).await.unwrap(), !privileged);
            assert_eq!(auth.may_use_totp(&u).await.unwrap(), !privileged);
            assert_eq!(
                auth.email_code_refused(&u).await.unwrap(),
                privileged || with_key,
                "emailed code: {what}"
            );
            // A session there is already, by how it began.
            for (by, valid) in [(SignedBy::Other, !privileged), (SignedBy::Passkey, true)] {
                let token = auth
                    .start_session(u.id, Stage::Full, by, None, "test")
                    .await
                    .unwrap();
                let s = auth.session(&token).await.unwrap();
                assert_eq!(s.is_some(), valid, "session by {by:?}: {what}");
            }
        }
    }
    t.cleanup().await;
}

/// The only administrator, with a choice due and no passkey, gets in with a
/// setup link from the shell and chooses.
#[tokio::test(flavor = "multi_thread")]
async fn the_last_administrator_chooses_after_a_setup_link() {
    let Some((t, auth)) = setup("auth_choice_last").await else {
        return;
    };
    let u = undecided(&t, &auth, "root@example.org", ["editor", "super_admin"]).await;
    let link = auth.setup_link(u.id).await.unwrap();
    let token = link.split("token=").nth(1).unwrap();
    let opts = auth.passkey_creation_options(&u).await.unwrap();
    let credential = SoftKey::new().create(&opts, ORIGIN);
    let (u, _) = auth.finish_setup(token, &credential, "").await.unwrap();
    let (_, s) = session(&auth, &u).await;
    auth.choose_role(&s, "super_admin", &actor(&u))
        .await
        .unwrap();
    let u = auth.user(u.id).await.unwrap().unwrap();
    assert_eq!(roles_of(&u), ["super_admin"]);
    t.cleanup().await;
}

/// Behind the rule on sessions, the choice itself refuses a privileged role
/// to a session that proved only a passkey added in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_passkey_added_in_the_session_chooses_no_privileged_role() {
    use engine_auth::SignedBy;

    let Some((t, auth)) = setup("auth_choice_proof").await else {
        return;
    };
    user(&auth, "root@example.org", &["super_admin"]).await;
    let u = undecided(&t, &auth, "two@example.org", ["editor", "contributor"]).await;
    let token = auth
        .start_session(u.id, Stage::Full, SignedBy::Other, None, "test")
        .await
        .unwrap();
    let mut k = key(&auth, &u).await;
    let answer = assert_with(&auth, &u, &mut k).await;
    let s = reread(&auth, &token).await;
    assert!(
        auth.recheck(&s, Proof::Passkey(&answer), None)
            .await
            .unwrap()
    );
    let mut s = reread(&auth, &token).await;
    assert!(s.checked_within(1) && !s.proved);
    engine_db::testing::exec_sql(
        t.users(),
        &format!(
            "INSERT INTO engine_user_roles (user_id, role) VALUES ({}, 'developer')",
            u.id
        ),
    )
    .await
    .unwrap();
    assert!(auth.session(&token).await.unwrap().is_none());
    s.access = auth.access(&u).await.unwrap();
    let r = auth.choose_role(&s, "developer", &actor(&u)).await;
    assert!(matches!(r, Err(AuthError::Invalid(_))), "{r:?}");
    auth.choose_role(&s, "editor", &actor(&u)).await.unwrap();
    let u = auth.user(u.id).await.unwrap().unwrap();
    assert_eq!(roles_of(&u), ["editor"]);
    t.cleanup().await;
}

/// Deleting a role leaves the accounts that held it with the roles they
/// have left: a choice among several, none with one. Only an account that
/// held the old all-powerful `admin` gets all the upgrade choices (R14).
#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_role_offers_no_role_never_held() {
    use engine_auth::roles::UPGRADE_CHOICES;

    let Some((t, auth)) = setup("auth_choice_deleted").await else {
        return;
    };
    let root = user(&auth, "root@example.org", &["super_admin"]).await;
    let role = auth
        .create_role(
            "reviewer",
            "Reviewer",
            &Default::default(),
            &engine_lifecycle::Actor::console(),
        )
        .await
        .unwrap();
    let mut held = Vec::new();
    // (roles held, choices once `reviewer` is gone, signs in as privileged)
    let none: &[&str] = &[];
    for (i, (roles, choices, privileged)) in [
        (["editor", "reviewer"], none, false),
        (["contributor", "reviewer"], none, false),
        (["developer", "reviewer"], none, true),
        (["super_admin", "reviewer"], none, true),
        // Beside another role `admin` is from before the role set (R14).
        (["admin", "reviewer"], &UPGRADE_CHOICES, true),
    ]
    .into_iter()
    .enumerate()
    {
        let u = undecided(&t, &auth, &format!("two{i}@example.org"), roles).await;
        held.push((u, roles[0], choices, privileged));
    }
    let three = undecided(
        &t,
        &auth,
        "three@example.org",
        ["editor", "contributor", "reviewer"],
    )
    .await;
    let only = user(&auth, "only@example.org", &["reviewer"]).await;

    // A new label or new rights change nobody's choices.
    let role = auth
        .update_role(
            "reviewer",
            role.version,
            "Checker",
            &Default::default(),
            &engine_auth::Access::full(),
            &engine_lifecycle::Actor::console(),
        )
        .await
        .unwrap();
    for (u, kept, ..) in &held {
        let acc = auth.access(u).await.unwrap();
        assert_eq!(acc.role_choices, [*kept, "reviewer"]);
    }

    auth.delete_role("reviewer", role.version, &Actor::console())
        .await
        .unwrap();
    for (u, kept, choices, privileged) in &held {
        let u = auth.user(u.id).await.unwrap().unwrap();
        assert_eq!(roles_of(&u), [*kept]);
        let acc = auth.access(&u).await.unwrap();
        assert_eq!(acc.role_choices, *choices, "{kept}");
        assert_eq!(acc.role_choice_due, !choices.is_empty(), "{kept}");
        assert_eq!(acc.signs_in_as_privileged(), *privileged, "{kept}");
        let (_, s) = session(&auth, &u).await;
        let r = auth.choose_role(&s, "super_admin", &actor(&u)).await;
        assert_eq!(r.is_ok(), *kept == "admin", "{kept}: {r:?}");
    }
    let acc = auth.access(&three).await.unwrap();
    assert_eq!(acc.role_choices, ["editor", "contributor"]);
    assert!(acc.role_choice_due && !acc.signs_in_as_privileged());
    let only = auth.user(only.id).await.unwrap().unwrap();
    assert!(roles_of(&only).is_empty());
    assert!(!auth.access(&only).await.unwrap().role_choice_due);
    assert!(auth.access(&root).await.unwrap().is_super_admin());
    t.cleanup().await;
}

/// Whoever may manage roles without being a super-admin does not widen its
/// own; and the audit log has a role's end with what it allowed.
#[tokio::test(flavor = "multi_thread")]
async fn own_role_is_not_changed_and_deleting_one_is_audited() {
    let Some((t, auth)) = setup("auth_own_role").await else {
        return;
    };
    let console = Actor::console();
    let manage: engine_auth::Grants =
        serde_json::from_value(serde_json::json!({ "users": true })).unwrap();
    let more: engine_auth::Grants =
        serde_json::from_value(serde_json::json!({ "users": true, "taxonomy": true })).unwrap();
    for name in ["people", "other"] {
        auth.create_role(name, "Label", &manage, &console)
            .await
            .unwrap();
    }
    let ann = user(&auth, "ann@example.org", &["people"]).await;
    let sup = user(&auth, "sup@example.org", &["super_admin"]).await;
    let (own, sup) = (
        auth.access(&ann).await.unwrap(),
        auth.access(&sup).await.unwrap(),
    );
    assert!(own.can_manage_users() && !own.is_admin());

    let r = auth
        .update_role("people", 1, "Label", &more, &own, &actor(&ann))
        .await;
    assert!(
        matches!(&r, Err(AuthError::Invalid(e)) if e[0].0 == "own_role"),
        "{r:?}"
    );
    let now = auth.role("people").await.unwrap().unwrap();
    assert_eq!((now.version, &now.grants), (1, &manage));
    // Its label, and a role it doesn't hold, it may; a super-admin all.
    for (name, v, label, g, by) in [
        ("people", 1, "People", &manage, &own),
        ("other", 1, "Label", &more, &own),
        ("people", 2, "People", &more, &sup),
    ] {
        auth.update_role(name, v, label, g, by, &console)
            .await
            .unwrap();
    }

    let deleted = "SELECT coalesce(string_agg(actor || ' ' || object_id || ' ' ||
            (changes #>> '{label,from}') || ' ' || (changes #>> '{grants,from,taxonomy}') || ' ' ||
            coalesce(changes #>> '{grants,to}', 'gone'), ','), '')
        FROM engine_audit WHERE object_type = 'role' AND action = 'delete'";
    let log = async || {
        engine_db::testing::query_text(&t.db, deleted)
            .await
            .unwrap()
    };
    // Refused (another version; a privileged role): nothing is written.
    assert!(auth.delete_role("other", 1, &actor(&ann)).await.is_err());
    assert!(auth.delete_role("admin", 1, &actor(&ann)).await.is_err());
    assert_eq!(log().await, "");
    auth.delete_role("other", 2, &actor(&ann)).await.unwrap();
    assert_eq!(log().await, "ann@example.org other Label true gone");
    // So the export has it too, whichever database the change was made in.
    use engine_lifecycle::export::{Format, PAGE, read, settle};
    let upto = settle(&t.db, 0, std::time::Duration::from_secs(10))
        .await
        .unwrap()
        .upto;
    let lines: Vec<String> = read(&t.db, &Default::default(), 0, upto, PAGE)
        .await
        .unwrap()
        .iter()
        .map(|e| e.line(Format::Json, "example.org"))
        .collect();
    let role_ends = lines
        .iter()
        .filter(|l| l.contains("\"delete\"") && l.contains("ann@example.org"));
    assert_eq!(role_ends.count(), 1, "{lines:?}");
    drop(auth);
    t.cleanup().await;
}
