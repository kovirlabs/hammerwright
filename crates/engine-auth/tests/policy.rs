//! The password policy: off by default, on only with the disclosure
//! acknowledged and an audit entry, never for administrators; the
//! breached-password list. Needs ENGINE_TEST_DATABASE_URL; skipped
//! otherwise. Needs `roles` (it gives accounts the admin and editor roles).
#![cfg(feature = "roles")]

use std::sync::Arc;

use engine_auth::notify::MemoryNotifier;
use engine_auth::policy::TurnOn;
use engine_auth::webauthn::softkey::SoftKey;
use engine_auth::{Auth, AuthConfig, AuthError, LoginResult, Registered, Registration, Stage};
use engine_db::testing::{TestDb, query_i64, query_text};
use engine_lifecycle::Actor;

const PW: &str = "a long enough password";
const BREACHED: &str = "password12345";
const ORIGIN: &str = "http://localhost:4400";

fn turn<'a>(acknowledged: bool, phrase: &'a str, credential: &'a str) -> TurnOn<'a> {
    TurnOn {
        acknowledged,
        phrase,
        credential,
    }
}

fn field_refused(r: Result<(), AuthError>, field: &str) -> bool {
    matches!(r, Err(AuthError::Invalid(e)) if e.iter().any(|(f, _)| f == field))
}

#[tokio::test(flavor = "multi_thread")]
async fn passwords_are_off_until_acknowledged_and_never_for_admins() {
    let Some(mut t) = TestDb::create("auth_policy").await else {
        return;
    };
    t.migrate(&engine_lifecycle::migrations()).await.unwrap();
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let app = t.request_pools().await.unwrap();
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
        .create_user(
            "admin@example.org",
            "Admin",
            Some(PW),
            &["admin".into()],
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let ed = auth
        .create_user(
            "ed@example.org",
            "Ed",
            Some(PW),
            &["editor".into()],
            &Actor::system("test"),
        )
        .await
        .unwrap();
    // Breached passwords are refused wherever one is set.
    assert!(matches!(
        auth.create_user("x@example.org", "X", Some(BREACHED), &[], &Actor::system("test")).await,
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
        auth.set_password(ed.id, "another long password", None, &Actor::system("test"))
            .await
            .is_err()
    );
    let reg = auth
        .register("reg@example.org", "Reg", None, Some("192.0.2.9"))
        .await
        .unwrap();
    let Registered::Account(reg) = reg else {
        panic!("made at once")
    };
    assert!(!auth.has_password(reg.id).await.unwrap());
    assert!(
        auth.setup_path(reg.id)
            .await
            .unwrap()
            .starts_with("/account/setup/?token=")
    );
    // A password sign-up is refused while the policy is off.
    assert!(matches!(
        auth.register("pw@example.org", "Pw", Some(PW), None).await,
        Err(AuthError::Invalid(_))
    ));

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
        auth.set_password(
            admin.id,
            "another long password",
            None,
            &Actor::system("test")
        )
        .await
        .is_err()
    );
    assert!(matches!(
        auth.set_password(ed.id, BREACHED, None, &Actor::system("test")).await,
        Err(AuthError::Invalid(e)) if e[0].1.contains("breaches")
    ));
    auth.set_password(ed.id, "another long password", None, &Actor::system("test"))
        .await
        .unwrap();
    assert!(matches!(
        auth.register("reg2@example.org", "Reg", Some(""), None)
            .await,
        Err(AuthError::Invalid(_))
    ));
    // On: passkey sign-ups still work, password ones too.
    let reg3 = auth
        .register("reg3@example.org", "Reg", None, None)
        .await
        .unwrap();
    let Registered::Account(reg3) = reg3 else {
        panic!("made at once")
    };
    assert!(!auth.has_password(reg3.id).await.unwrap());
    let reg4 = auth
        .register("reg4@example.org", "Reg", Some(PW), None)
        .await
        .unwrap();
    let Registered::Account(reg4) = reg4 else {
        panic!("made at once")
    };
    assert!(auth.has_password(reg4.id).await.unwrap());
    // TOTP follows the switch: editors may, administrators never.
    assert!(auth.may_use_totp(&ed).await.unwrap());
    assert!(!auth.may_use_totp(&admin).await.unwrap());

    // Off again: audited too.
    auth.set_passwords(false, false, &actor).await.unwrap();
    assert!(!auth.passwords_on().await.unwrap());
    assert!(!auth.may_use_totp(&ed).await.unwrap());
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

/// D012: turning passwords + TOTP on from the admin takes the disclosure,
/// the typed phrase and a fresh passkey assertion in one request; the
/// host file can forbid them for every site; privileged roles never get
/// a password or TOTP.
#[tokio::test(flavor = "multi_thread")]
async fn turning_passwords_on_takes_the_ceremony_and_the_host_wins() {
    let Some(mut t) = TestDb::create("auth_policy_ceremony").await else {
        return;
    };
    t.migrate(&engine_lifecycle::migrations()).await.unwrap();
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let app = t.request_pools().await.unwrap();
    let make = |forbid: bool| {
        let mut cfg = AuthConfig {
            admin_passkeys: 0,
            ..Default::default()
        };
        cfg.host_forbids_passwords = forbid;
        Auth::new(
            app.clone(),
            cfg,
            "Test",
            ORIGIN,
            Arc::new(MemoryNotifier::default()),
        )
    };
    let auth = make(false);
    let admin = auth
        .create_user(
            "admin@example.org",
            "Admin",
            None,
            &["admin".into()],
            &Actor::system("test"),
        )
        .await
        .unwrap();
    let mut k = SoftKey::new();
    let opts = auth.passkey_creation_options(&admin).await.unwrap();
    auth.add_passkey(&admin, &k.create(&opts, ORIGIN), "", &Actor::system("test"))
        .await
        .unwrap();
    let admin = auth.user(admin.id).await.unwrap().unwrap();
    let token = auth
        .start_session(
            admin.id,
            Stage::Full,
            engine_auth::SignedBy::Passkey,
            None,
            "test",
        )
        .await
        .unwrap();
    let s = auth.session(&token).await.unwrap().unwrap();
    let actor = Actor::admin(&admin.email, "req-c".into());
    assert_eq!(auth.confirmation_phrase().unwrap(), "localhost");

    // A fresh assertion, but no phrase, a wrong one or no acknowledgement:
    // refused before the assertion is spent.
    let opts = auth.confirm_options(admin.id).await.unwrap();
    let cred = k.get(&opts, ORIGIN);
    assert!(field_refused(
        auth.turn_passwords_on(&s, turn(true, "", &cred), None, &actor)
            .await,
        "phrase"
    ));
    assert!(field_refused(
        auth.turn_passwords_on(&s, turn(true, "example.org", &cred), None, &actor)
            .await,
        "phrase"
    ));
    assert!(field_refused(
        auth.turn_passwords_on(&s, turn(false, "localhost", &cred), None, &actor)
            .await,
        "acknowledge"
    ));
    // The session alone is not enough, nor a sign-in challenge's answer.
    assert!(field_refused(
        auth.turn_passwords_on(&s, turn(true, "localhost", ""), None, &actor)
            .await,
        "credential"
    ));
    let login = auth.passkey_request_options().await.unwrap();
    let signin = k.get(&login, ORIGIN);
    assert!(field_refused(
        auth.turn_passwords_on(&s, turn(true, "localhost", &signin), None, &actor)
            .await,
        "credential"
    ));
    assert!(!auth.passwords_on().await.unwrap());
    // All three: on, audited.
    auth.turn_passwords_on(&s, turn(true, " LocalHost ", &cred), None, &actor)
        .await
        .unwrap();
    assert!(auth.passwords_on().await.unwrap());
    // Off: no ceremony. A stale assertion (its challenge used) is refused.
    auth.set_passwords(false, false, &actor).await.unwrap();
    assert!(field_refused(
        auth.turn_passwords_on(&s, turn(true, "localhost", &cred), None, &actor)
            .await,
        "credential"
    ));
    assert!(!auth.passwords_on().await.unwrap());
    assert_eq!(
        query_i64(
            &t.db,
            "SELECT count(*) FROM engine_audit WHERE object_type = 'auth_policy'"
        )
        .await
        .unwrap(),
        2
    );

    // Privileged roles: never a password or TOTP, whatever the policy.
    auth.set_passwords(true, true, &actor).await.unwrap();
    let ed = auth
        .create_user(
            "ed@example.org",
            "Ed",
            Some(PW),
            &["editor".into()],
            &Actor::system("test"),
        )
        .await
        .unwrap();
    assert!(auth.may_use_totp(&ed).await.unwrap());
    for role in ["super_admin", "admin", "developer"] {
        let email = format!("{role}-pw@example.org");
        let u = auth
            .create_user(&email, "", Some(PW), &[role.into()], &Actor::system("test"))
            .await
            .unwrap();
        assert!(
            matches!(
                auth.login(&email, PW, None).await.unwrap(),
                LoginResult::Invalid
            ),
            "{role} signed in with a password"
        );
        assert!(!auth.may_use_password(&u).await.unwrap(), "{role}");
        assert!(!auth.may_use_totp(&u).await.unwrap(), "{role}");
    }

    // The host forbids: the site's own "on" no longer counts, and neither
    // the admin's ceremony nor the host shell can turn it on.
    let strict = make(true);
    assert!(!strict.passwords_on().await.unwrap());
    let p = strict.password_policy().await.unwrap();
    assert!(!p.on && p.host_forbids);
    assert!(!strict.may_use_totp(&ed).await.unwrap());
    assert!(matches!(
        strict.login(&ed.email, PW, None).await.unwrap(),
        LoginResult::Invalid
    ));
    assert!(field_refused(
        strict.set_passwords(true, true, &actor).await,
        "passwords"
    ));
    let opts = strict.confirm_options(admin.id).await.unwrap();
    let cred = k.get(&opts, ORIGIN);
    assert!(field_refused(
        strict
            .turn_passwords_on(&s, turn(true, "localhost", &cred), None, &actor)
            .await,
        "passwords"
    ));
    // Turning off stays possible.
    strict.set_passwords(false, false, &actor).await.unwrap();
}

/// The retired `require_totp_for_admins`: `false` still loads (older
/// `site.toml` files), `true` is refused (D012).
#[test]
fn require_totp_for_admins_is_retired() {
    let table = |v: bool| -> toml::Table {
        toml::from_str(&format!("require_totp_for_admins = {v}")).unwrap()
    };
    assert!(AuthConfig::from_site(Some(&table(false))).is_ok());
    let e = AuthConfig::from_site(Some(&table(true))).unwrap_err();
    assert!(e.to_string().contains("retired"), "{e}");
}
