//! Passwordless sign-in on a real database, with a software passkey:
//! enrolment, sign-in, replays, the removal floor, recovery codes and the
//! single-use setup link. Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

use std::sync::Arc;

use engine_auth::webauthn::softkey::SoftKey;
use engine_auth::{Auth, AuthConfig, AuthError, LogNotifier, LoginResult};
use engine_db::testing::TestDb;

const ORIGIN: &str = "http://localhost:4400";

fn refused<T: std::fmt::Debug>(r: Result<T, AuthError>) {
    assert!(matches!(r, Err(AuthError::Invalid(_))), "{r:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn passkeys_recovery_codes_and_setup_links() {
    let Some(mut t) = TestDb::create("auth_passkeys").await else {
        return;
    };
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let app = t.request_pools().await.unwrap();
    let auth = Auth::new(
        app.clone(),
        AuthConfig::default(),
        "Test",
        ORIGIN,
        Arc::new(LogNotifier),
    );

    // The first administrator: created without a password, set up by link.
    let ada = auth
        .create_user(
            "ada@example.org",
            "Ada",
            None,
            &[],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    let link = auth.setup_link(ada.id).await.unwrap();
    assert!(link.starts_with(&format!("{ORIGIN}/account/setup/?token=")));
    let token = link.split_once("token=").unwrap().1.to_string();
    assert_eq!(auth.setup_user(&token).await.unwrap().unwrap().id, ada.id);
    assert!(auth.setup_user("nonsense").await.unwrap().is_none());

    let mut phone = SoftKey::new();
    let opts = auth.passkey_creation_options(&ada).await.unwrap();
    assert_eq!(opts["publicKey"]["rp"]["id"], "localhost");
    // The handle is random, never the account number or address.
    assert_ne!(opts["publicKey"]["user"]["id"], "MQ");
    let answer = phone.create(&opts, ORIGIN);
    let (ada, key) = auth.finish_setup(&token, &answer, " Phone ").await.unwrap();
    assert_eq!(key.name, "Phone");
    assert_eq!(ada.passkeys, 1);
    // The link and the challenge both worked once.
    assert!(auth.setup_user(&token).await.unwrap().is_none());
    assert!(matches!(
        auth.finish_setup(&token, &answer, "again").await,
        Err(AuthError::NotFound)
    ));
    refused(
        auth.add_passkey(
            &ada,
            &answer,
            "again",
            &engine_lifecycle::Actor::system("test"),
        )
        .await,
    );

    // Sign in with it; the answer cannot be replayed.
    let opts = auth.passkey_request_options().await.unwrap();
    let answer = phone.get(&opts, ORIGIN);
    match auth
        .passkey_login(&answer, Some("192.0.2.1"))
        .await
        .unwrap()
    {
        LoginResult::Ok(u) => assert_eq!(u.id, ada.id),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        auth.passkey_login(&answer, Some("192.0.2.1"))
            .await
            .unwrap(),
        LoginResult::Invalid
    );
    // Another site's origin (a phishing page relaying the challenge).
    let opts = auth.passkey_request_options().await.unwrap();
    let phished = phone.get(&opts, "https://evil.example");
    assert_eq!(
        auth.passkey_login(&phished, None).await.unwrap(),
        LoginResult::Invalid
    );
    // An unknown passkey.
    let opts = auth.passkey_request_options().await.unwrap();
    let stranger = SoftKey::new().get(&opts, ORIGIN);
    assert_eq!(
        auth.passkey_login(&stranger, None).await.unwrap(),
        LoginResult::Invalid
    );

    // An administrator needs one passkey and a backup (tests/backup.rs);
    // a second passkey cannot be the same credential.
    assert_eq!(auth.passkeys_required(true), 1);
    assert_eq!(auth.passkeys_required(false), 0);
    let opts = auth.passkey_creation_options(&ada).await.unwrap();
    assert_eq!(
        opts["publicKey"]["excludeCredentials"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    refused(
        auth.add_passkey(
            &ada,
            &phone.create(&opts, ORIGIN),
            "",
            &engine_lifecycle::Actor::system("test"),
        )
        .await,
    );
    let opts = auth.passkey_creation_options(&ada).await.unwrap();
    let mut laptop = SoftKey::new();
    let k2 = auth
        .add_passkey(
            &ada,
            &laptop.create(&opts, ORIGIN),
            "",
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    assert_eq!(k2.name, "Passkey 2");
    let ada = auth.user(ada.id).await.unwrap().unwrap();
    assert_eq!(ada.passkeys, 2);
    let keys = auth.passkeys(ada.id).await.unwrap();
    assert_eq!(keys.len(), 2);

    // Removal keeps the floor: one and the backup passkey for an
    // administrator without confirmed recovery codes, one for an account
    // without a password; another account's key is not found.
    refused(
        auth.remove_passkey(&ada, true, k2.id, &engine_lifecycle::Actor::system("test"))
            .await,
    );
    auth.remove_passkey(&ada, false, k2.id, &engine_lifecycle::Actor::system("test"))
        .await
        .unwrap();
    refused(
        auth.remove_passkey(
            &ada,
            false,
            keys[0].id,
            &engine_lifecycle::Actor::system("test"),
        )
        .await,
    );
    let bob = auth
        .create_user(
            "bob@example.org",
            "",
            Some("a long enough password"),
            &[],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    assert!(matches!(
        auth.remove_passkey(
            &bob,
            false,
            keys[0].id,
            &engine_lifecycle::Actor::system("test")
        )
        .await,
        Err(AuthError::NotFound)
    ));
    // A passkey registered to one account cannot join another.
    let opts = auth.passkey_creation_options(&bob).await.unwrap();
    refused(
        auth.add_passkey(
            &bob,
            &phone.create(&opts, ORIGIN),
            "",
            &engine_lifecycle::Actor::system("test"),
        )
        .await,
    );
    // A challenge issued to one account does not enrol another.
    let opts = auth.passkey_creation_options(&ada).await.unwrap();
    refused(
        auth.add_passkey(
            &bob,
            &laptop.create(&opts, ORIGIN),
            "",
            &engine_lifecycle::Actor::system("test"),
        )
        .await,
    );

    // Recovery codes: ten, single use, loose about case and dashes.
    let codes = auth
        .new_recovery_codes(ada.id, &engine_lifecycle::Actor::system("test"))
        .await
        .unwrap();
    assert_eq!(codes.len(), 10);
    assert_eq!(auth.recovery_codes_left(ada.id).await.unwrap(), 10);
    let loose = codes[0].to_lowercase().replace('-', " ");
    assert!(matches!(
        auth.recovery_login("ADA@example.org", &loose, None)
            .await
            .unwrap(),
        LoginResult::Ok(_)
    ));
    assert_eq!(
        auth.recovery_login("ada@example.org", &codes[0], None)
            .await
            .unwrap(),
        LoginResult::Invalid
    );
    assert_eq!(
        auth.recovery_login("bob@example.org", &codes[1], None)
            .await
            .unwrap(),
        LoginResult::Invalid
    );
    assert_eq!(auth.recovery_codes_left(ada.id).await.unwrap(), 9);
    // New codes replace the old ones once one is typed back.
    let new = auth
        .new_recovery_codes(ada.id, &engine_lifecycle::Actor::system("test"))
        .await
        .unwrap();
    assert!(auth.confirm_recovery_code(ada.id, &new[0]).await.unwrap());
    assert_eq!(
        auth.recovery_login("ada@example.org", &codes[1], None)
            .await
            .unwrap(),
        LoginResult::Invalid
    );

    drop(auth);
    drop(app);
    t.cleanup().await;
}
