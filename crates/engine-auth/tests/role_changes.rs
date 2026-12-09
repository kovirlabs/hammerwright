//! The role set and privileged role changes (g2a, R14/R15), and fresh
//! credential checks (R17). Needs ENGINE_TEST_DATABASE_URL; skipped
//! otherwise.
#![cfg(feature = "roles")]

use std::sync::Arc;

use engine_auth::notify::MemoryNotifier;
use engine_auth::roles::RoleChange;
use engine_auth::webauthn::softkey::SoftKey;
use engine_auth::{Action, Auth, AuthConfig, AuthError, Proof, Session, Stage, User};
use engine_db::migrate;
use engine_db::testing::TestDb;
use engine_lifecycle::Actor;

const ORIGIN: &str = "http://localhost:4400";

async fn setup(name: &str) -> Option<(TestDb, Auth)> {
    let mut t = TestDb::create(name).await?;
    migrate::apply(&t.db, &engine_lifecycle::migrations())
        .await
        .unwrap();
    migrate::apply(&t.db, &engine_auth::migrations())
        .await
        .unwrap();
    let app = t.request_role().await.unwrap();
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
    auth.create_user(email, "", None, &roles).await.unwrap()
}

async fn key(auth: &Auth, u: &User) -> SoftKey {
    let mut k = SoftKey::new();
    let opts = auth.passkey_creation_options(u).await.unwrap();
    auth.add_passkey(u, &k.create(&opts, ORIGIN), "")
        .await
        .unwrap();
    k
}

async fn session(auth: &Auth, u: &User) -> (String, Session) {
    let token = auth
        .start_session(u.id, Stage::Full, None, "test")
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
        auth.update_role("admin", r.version, "X", &Default::default())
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
    let codes = auth.new_recovery_codes(ed.id).await.unwrap();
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
        .execute(&t.db)
        .await
        .unwrap();
    engine_db::sql::query(include_str!(
        "../migrations/postgres/roles_0004_one_role.sql"
    ))
    .execute(&t.db)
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
