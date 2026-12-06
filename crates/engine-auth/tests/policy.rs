//! The password policy: off by default, on only with the disclosure
//! acknowledged and an audit entry, never for administrators; the
//! breached-password list. Needs ENGINE_TEST_DATABASE_URL; skipped
//! otherwise. Needs `roles` (it gives accounts the admin and editor roles).
#![cfg(feature = "roles")]

use std::sync::Arc;

use engine_auth::notify::MemoryNotifier;
use engine_auth::{Auth, AuthConfig, AuthError, LoginResult, Registration};
use engine_db::migrate;
use engine_db::testing::{TestDb, query_i64, query_text};
use engine_lifecycle::Actor;

const PW: &str = "a long enough password";
const BREACHED: &str = "password12345";

#[tokio::test(flavor = "multi_thread")]
async fn passwords_are_off_until_acknowledged_and_never_for_admins() {
    let Some(mut t) = TestDb::create("auth_policy").await else {
        return;
    };
    migrate::apply(&t.db, &engine_lifecycle::migrations())
        .await
        .unwrap();
    migrate::apply(&t.db, &engine_auth::migrations())
        .await
        .unwrap();
    let app = t.request_role().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("breached.bin");
    let lines = format!("{}:42\n", engine_auth::breached::sha1_hex(BREACHED));
    engine_auth::breached::import(lines.as_bytes(), &list, 0).unwrap();
    let mut cfg = AuthConfig {
        admin_passkeys: 0,
        registration: Registration::Open,
        verify_email: false,
        default_roles: vec!["editor".into()],
        ..Default::default()
    };
    cfg.breached = Some(Arc::new(
        engine_auth::breached::BreachedList::open(&list).unwrap(),
    ));
    let auth = Auth::new(
        app,
        cfg,
        "Test",
        "http://localhost:4400",
        Arc::new(MemoryNotifier::default()),
    );
    let admin = auth
        .create_user("admin@example.org", "Admin", Some(PW), &["admin".into()])
        .await
        .unwrap();
    let ed = auth
        .create_user("ed@example.org", "Ed", Some(PW), &["editor".into()])
        .await
        .unwrap();
    // Breached passwords are refused wherever one is set.
    assert!(matches!(
        auth.create_user("x@example.org", "X", Some(BREACHED), &[]).await,
        Err(AuthError::Invalid(e)) if e[0].1.contains("breaches")
    ));

    // Off by default: the right password does not sign in, and is not
    // counted as a failure; registration makes accounts without one.
    assert!(!auth.passwords_on().await.unwrap());
    assert!(matches!(
        auth.login(&ed.email, PW, None).await.unwrap(),
        LoginResult::Invalid
    ));
    assert!(
        auth.set_password(ed.id, "another long password", None)
            .await
            .is_err()
    );
    let reg = auth
        .register("reg@example.org", "Reg", "", Some("192.0.2.9"))
        .await
        .unwrap();
    assert!(!auth.has_password(reg.id).await.unwrap());

    // Turning them on needs the acknowledgement, and is audited.
    let actor = Actor::admin(&admin.email, "req-1".into());
    assert!(matches!(
        auth.set_passwords(true, false, &actor).await,
        Err(AuthError::Invalid(_))
    ));
    assert!(!auth.passwords_on().await.unwrap());
    auth.set_passwords(true, true, &actor).await.unwrap();
    assert!(auth.passwords_on().await.unwrap());
    assert_eq!(
        query_text(
            &t.db,
            "SELECT actor || ' ' || object_type || ' ' || note FROM engine_audit \
             WHERE object_id = 'passwords' ORDER BY id DESC LIMIT 1"
        )
        .await
        .unwrap(),
        format!(
            "admin@example.org auth_policy passwords turned on; disclosure {} acknowledged",
            engine_auth::policy::DISCLOSURE_VERSION
        )
    );
    let p = auth.password_policy().await.unwrap();
    assert_eq!(p.changed_by.as_deref(), Some("admin@example.org"));

    // On: editors sign in with theirs; administrators never do.
    assert!(matches!(
        auth.login(&ed.email, PW, None).await.unwrap(),
        LoginResult::Ok(_)
    ));
    assert!(matches!(
        auth.login(&admin.email, PW, None).await.unwrap(),
        LoginResult::Invalid
    ));
    assert!(
        auth.set_password(admin.id, "another long password", None)
            .await
            .is_err()
    );
    assert!(matches!(
        auth.set_password(ed.id, BREACHED, None).await,
        Err(AuthError::Invalid(e)) if e[0].1.contains("breaches")
    ));
    auth.set_password(ed.id, "another long password", None)
        .await
        .unwrap();
    assert!(matches!(
        auth.register("reg2@example.org", "Reg", "", None).await,
        Err(AuthError::Invalid(_))
    ));

    // Off again: audited too.
    auth.set_passwords(false, false, &actor).await.unwrap();
    assert!(!auth.passwords_on().await.unwrap());
    assert!(matches!(
        auth.login(&ed.email, "another long password", None)
            .await
            .unwrap(),
        LoginResult::Invalid
    ));
    assert_eq!(
        query_i64(
            &t.db,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'auth_policy'"
        )
        .await
        .unwrap(),
        2
    );
}
