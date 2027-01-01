//! The administrators' backup (DECISIONS.md D008) and who may sign in by
//! emailed code (D009), on a real database as the request role: each role
//! by passkey count by backup state. Needs ENGINE_TEST_DATABASE_URL;
//! skipped otherwise.

use std::sync::Arc;

use engine_auth::notify::MemoryNotifier;
use engine_auth::webauthn::softkey::SoftKey;
use engine_auth::{Auth, AuthConfig, AuthError, LoginResult, User};
use engine_db::testing::TestDb;

const ORIGIN: &str = "http://localhost:4400";

async fn setup(name: &str, admin_passkeys: i64) -> Option<(TestDb, Auth, Arc<MemoryNotifier>)> {
    let mut t = TestDb::create(name).await?;
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let app = t.request_pools().await.unwrap();
    let mail = Arc::new(MemoryNotifier::default());
    let cfg = AuthConfig {
        admin_passkeys,
        ..Default::default()
    };
    let auth = Auth::new(app, cfg, "Test", ORIGIN, mail.clone());
    Some((t, auth, mail))
}

async fn add_key(auth: &Auth, user: &User) -> (User, i64) {
    let opts = auth.passkey_creation_options(user).await.unwrap();
    let k = auth
        .add_passkey(
            user,
            &SoftKey::new().create(&opts, ORIGIN),
            "",
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    (fresh(auth, user).await, k.id)
}

async fn fresh(auth: &Auth, user: &User) -> User {
    auth.user(user.id).await.unwrap().unwrap()
}

fn refused<T: std::fmt::Debug>(r: Result<T, AuthError>) {
    assert!(matches!(r, Err(AuthError::Invalid(_))), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_by_passkeys_and_confirmed_codes() {
    let Some((t, auth, _)) = setup("auth_backup", 1).await else {
        return;
    };
    // One passkey by default; only administrators owe it and the backup.
    assert_eq!(auth.passkeys_required(true), 1);
    assert_eq!(auth.passkeys_required(false), 0);
    assert!(auth.backup_step_on());
    let ada = auth
        .create_user(
            "ada@example.org",
            "",
            None,
            &[],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    // No passkey: the passkey rule stops them first, not the backup.
    assert!(!auth.backup_confirmed(&ada, true));
    assert!(!auth.backup_step_due(&ada, true));
    // Rules never apply to accounts that are not administrators.
    assert!(auth.backup_confirmed(&ada, false));
    assert!(!auth.backup_step_due(&ada, false));

    let (ada, k1) = add_key(&auth, &ada).await;
    assert!(auth.backup_step_due(&ada, true));
    assert!(!auth.backup_step_due(&ada, false));

    // A first set is live at once but not a backup until confirmed.
    let codes = auth
        .new_recovery_codes(ada.id, &engine_lifecycle::Actor::system("test"))
        .await
        .unwrap();
    let ada = fresh(&auth, &ada).await;
    assert_eq!(ada.backup_codes, 0);
    assert!(auth.backup_step_due(&ada, true));
    assert!(!auth.recovery_codes_pending(ada.id).await.unwrap());
    // A wrong code, or another account's, confirms nothing.
    assert!(
        !auth
            .confirm_recovery_code(ada.id, "AAAA-BBBB-CCCC-DDDD")
            .await
            .unwrap()
    );
    let bob = auth
        .create_user(
            "bob@example.org",
            "",
            None,
            &[],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    assert!(!auth.confirm_recovery_code(bob.id, &codes[3]).await.unwrap());
    // Typed back (loosely), it confirms the set and is not used up.
    let loose = codes[3].to_lowercase().replace('-', " ");
    assert!(auth.confirm_recovery_code(ada.id, &loose).await.unwrap());
    let ada = fresh(&auth, &ada).await;
    assert_eq!(ada.backup_codes, 10);
    assert!(auth.backup_confirmed(&ada, true));
    assert!(!auth.backup_step_due(&ada, true));
    assert_eq!(auth.recovery_codes_left(ada.id).await.unwrap(), 10);

    // A new set waits: the old codes still sign in and stay the backup;
    // an old code does not confirm the new set.
    let new = auth
        .new_recovery_codes(ada.id, &engine_lifecycle::Actor::system("test"))
        .await
        .unwrap();
    assert!(auth.recovery_codes_pending(ada.id).await.unwrap());
    let ada = fresh(&auth, &ada).await;
    assert_eq!(ada.backup_codes, 10);
    assert!(matches!(
        auth.recovery_login("ada@example.org", &new[0], None)
            .await
            .unwrap(),
        LoginResult::Invalid
    ));
    assert!(matches!(
        auth.recovery_login("ada@example.org", &codes[0], None)
            .await
            .unwrap(),
        LoginResult::Ok(_)
    ));
    assert!(!auth.confirm_recovery_code(ada.id, &codes[1]).await.unwrap());
    // A newer set replaces the waiting one.
    let newer = auth
        .new_recovery_codes(ada.id, &engine_lifecycle::Actor::system("test"))
        .await
        .unwrap();
    assert!(!auth.confirm_recovery_code(ada.id, &new[0]).await.unwrap());
    assert!(auth.confirm_recovery_code(ada.id, &newer[0]).await.unwrap());
    assert!(!auth.recovery_codes_pending(ada.id).await.unwrap());
    assert!(matches!(
        auth.recovery_login("ada@example.org", &codes[1], None)
            .await
            .unwrap(),
        LoginResult::Invalid
    ));
    let ada = fresh(&auth, &ada).await;
    assert_eq!(ada.backup_codes, 10);

    // Removal: with confirmed codes, one passkey may go down to the one
    // the rule asks for; without, the extra passkey is the backup.
    let (ada, k2) = add_key(&auth, &ada).await;
    auth.remove_passkey(&ada, true, k1, &engine_lifecycle::Actor::system("test"))
        .await
        .unwrap();
    let ada = fresh(&auth, &ada).await;
    refused(
        auth.remove_passkey(&ada, true, k2, &engine_lifecycle::Actor::system("test"))
            .await,
    );
    // Using up every confirmed code loses the backup.
    for c in &newer {
        auth.recovery_login("ada@example.org", c, None)
            .await
            .unwrap();
    }
    let ada = fresh(&auth, &ada).await;
    assert_eq!(ada.backup_codes, 0);
    assert!(auth.backup_step_due(&ada, true));
    // A second passkey is a backup too, and then it cannot be removed.
    let (ada, k3) = add_key(&auth, &ada).await;
    assert!(auth.backup_confirmed(&ada, true));
    refused(
        auth.remove_passkey(&ada, true, k3, &engine_lifecycle::Actor::system("test"))
            .await,
    );
    refused(
        auth.remove_passkey(&ada, true, k2, &engine_lifecycle::Actor::system("test"))
            .await,
    );
    // Not an administrator: down to one passkey (no password).
    auth.remove_passkey(&ada, false, k3, &engine_lifecycle::Actor::system("test"))
        .await
        .unwrap();

    drop(auth);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_rule_off_and_raised() {
    let Some((t, auth, _)) = setup("auth_backup_off", 0).await else {
        return;
    };
    let ada = auth
        .create_user(
            "ada@example.org",
            "",
            None,
            &[],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    let (ada, _) = add_key(&auth, &ada).await;
    assert!(!auth.backup_step_on());
    assert!(auth.backup_confirmed(&ada, true));
    assert!(!auth.backup_step_due(&ada, true));
    drop(auth);
    t.cleanup().await;

    // Two passkeys asked: two plus confirmed codes, or three.
    let Some((t, auth, _)) = setup("auth_backup_two", 2).await else {
        return;
    };
    let ada = auth
        .create_user(
            "ada@example.org",
            "",
            None,
            &[],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    let (ada, _) = add_key(&auth, &ada).await;
    assert!(!auth.backup_step_due(&ada, true));
    let (ada, _) = add_key(&auth, &ada).await;
    assert!(auth.backup_step_due(&ada, true));
    let (ada, _) = add_key(&auth, &ada).await;
    assert!(auth.backup_confirmed(&ada, true));
    drop(auth);
    t.cleanup().await;
}

/// Emailed codes by role (D009): administrators never; editors and
/// contributors until their first passkey; members always; held accounts
/// (signin.rs) never.
#[cfg(feature = "roles")]
#[tokio::test(flavor = "multi_thread")]
async fn emailed_code_by_role_and_passkeys() {
    use engine_auth::access::{Grants, TypeGrant};

    for admin_passkeys in [1, 0] {
        let Some((t, auth, mail)) =
            setup(&format!("auth_email_role_{admin_passkeys}"), admin_passkeys).await
        else {
            return;
        };
        let mut g = Grants::default();
        g.types.insert(
            "page".into(),
            TypeGrant {
                view: true,
                create: true,
                ..Default::default()
            },
        );
        auth.create_role("writer", "Writer", &g, &engine_lifecycle::Actor::console())
            .await
            .unwrap();
        let cases = [
            ("admin@example.org", "admin", true),
            ("editor@example.org", "editor", false),
            ("contrib@example.org", "writer", false),
            ("dev@example.org", "developer", true),
            ("member@example.org", "", false),
        ];
        for (email, role, admin) in cases {
            let roles: Vec<String> = if role.is_empty() {
                vec![]
            } else {
                vec![role.into()]
            };
            let user = auth
                .create_user(
                    email,
                    "",
                    None,
                    &roles,
                    &engine_lifecycle::Actor::system("test"),
                )
                .await
                .unwrap();
            let access = auth.access(&user).await.unwrap();
            assert_eq!(access.is_privileged(), admin, "{role}");
            let ask = |n: &str| {
                let auth = &auth;
                let mail = mail.clone();
                let email = email.to_string();
                let b = engine_auth::secret::token();
                let n = n.to_string();
                async move {
                    auth.request_email_signin(&email, &b, Some(&n))
                        .await
                        .unwrap();
                    // Security alerts (a passkey added) are not sign-ins.
                    auth.settle().await;
                    let mut sent = std::mem::take(&mut *mail.sent.lock().unwrap());
                    sent.retain(|m| m.template.starts_with("sign_in"));
                    assert_eq!(sent.len(), 1, "{email}");
                    (
                        sent[0].data["passkey_only"] == true,
                        b,
                        sent[0].data["code"].clone(),
                    )
                }
            };
            // No passkey: only administrators are refused.
            let (only, b, code) = ask("192.0.2.10").await;
            assert_eq!(only, admin, "{role} without a passkey");
            assert_eq!(auth.email_code_refused(&user).await.unwrap(), admin);
            let (user, _) = add_key(&auth, &user).await;
            // With a passkey: everyone who can open the admin is refused,
            // members are not.
            let (only2, _, _) = ask("192.0.2.11").await;
            assert_eq!(only2, !role.is_empty(), "{role} with a passkey");
            // A code sent before the passkey no longer signs an admin-area
            // account in.
            if !only {
                let r = auth
                    .email_code_login(&b, code.as_str().unwrap(), None)
                    .await
                    .unwrap();
                assert_eq!(matches!(r, LoginResult::Ok(_)), role.is_empty(), "{role}");
            }
            let _ = user;
        }
        drop(auth);
        t.cleanup().await;
    }
}

/// Without `roles` every account is an administrator: no emailed code.
#[cfg(not(feature = "roles"))]
#[tokio::test(flavor = "multi_thread")]
async fn emailed_code_refused_without_roles() {
    let Some((t, auth, mail)) = setup("auth_email_noroles", 0).await else {
        return;
    };
    let user = auth
        .create_user(
            "ada@example.org",
            "",
            None,
            &[],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    assert!(auth.email_code_refused(&user).await.unwrap());
    let b = engine_auth::secret::token();
    auth.request_email_signin("ada@example.org", &b, None)
        .await
        .unwrap();
    auth.settle().await;
    let sent = std::mem::take(&mut *mail.sent.lock().unwrap());
    assert_eq!(sent[0].data["passkey_only"], true);
    drop(auth);
    t.cleanup().await;
}
