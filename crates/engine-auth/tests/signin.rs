//! Emailed sign-in (link and code), throttles per target account and per
//! network, holds with reason codes and the owner's notice. Needs
//! ENGINE_TEST_DATABASE_URL; skipped otherwise.
//!
//! Without `roles` every account is an administrator, and administrators
//! never sign in by emailed code (D009; tests/backup.rs checks that).
#![cfg(feature = "roles")]

use std::sync::Arc;

use engine_auth::notify::{MemoryNotifier, Message};
use engine_auth::signin::{LinkResult, reason};
use engine_auth::{Auth, AuthConfig, LoginResult};
use engine_db::testing::{TestDb, exec_sql, query_i64, query_text};

const ORIGIN: &str = "http://localhost:4400";

fn browser() -> String {
    engine_auth::secret::token()
}

async fn take(auth: &Auth, n: &MemoryNotifier) -> Vec<Message> {
    auth.settle().await;
    std::mem::take(&mut *n.sent.lock().unwrap())
}

fn ok(r: LoginResult) -> engine_auth::User {
    match r {
        LoginResult::Ok(u) => u,
        other => panic!("not signed in: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn emailed_codes_throttles_and_holds() {
    let Some(mut t) = TestDb::create("auth_signin").await else {
        return;
    };
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let app = t.request_pools().await.unwrap();
    let mail = Arc::new(MemoryNotifier::default());
    let cfg = AuthConfig {
        admin_passkeys: 0,
        ..Default::default()
    };
    let auth = Auth::new(app.clone(), cfg, "Test", ORIGIN, mail.clone());
    // Password holds are part of what this checks: turn passwords on.
    t.migrate(&engine_lifecycle::migrations()).await.unwrap();
    auth.set_passwords(
        true,
        true,
        &engine_lifecycle::Actor::cli(Some("test".into())),
    )
    .await
    .unwrap();
    let ada = auth
        .create_user(
            "ada@example.org",
            "Ada",
            Some("a long enough password"),
            &[],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    let ip = Some("192.0.2.1");

    // Unknown and known addresses look the same to the asker; only a real
    // account gets mail.
    let b0 = browser();
    auth.request_email_signin("nobody@example.org", &b0, ip)
        .await
        .unwrap();
    assert!(take(&auth, &mail).await.is_empty());
    let b1 = browser();
    auth.request_email_signin(" ADA@example.org", &b1, ip)
        .await
        .unwrap();
    let sent = take(&auth, &mail).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].template, "sign_in_code");
    let code = sent[0].data["code"].as_str().unwrap().to_string();
    let link = sent[0].data["link"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 6);
    assert!(link.starts_with(&format!("{ORIGIN}/account/email/link/?token=")));
    let token = link.split_once("token=").unwrap().1.to_string();

    // Bound to the browser: the code from another browser does nothing,
    // the link elsewhere is "use the code", and neither uses it up.
    assert_eq!(
        auth.email_code_login(&b0, &code, ip).await.unwrap(),
        LoginResult::Invalid
    );
    assert!(matches!(
        auth.email_link_login(Some(&b0), &token).await.unwrap(),
        LinkResult::OtherBrowser
    ));
    assert!(matches!(
        auth.email_link_login(None, &token).await.unwrap(),
        LinkResult::OtherBrowser
    ));
    // The code, once, in the browser that asked; the link is then void.
    let wrong = if code == "000000" { "111111" } else { "000000" };
    assert_eq!(
        auth.email_code_login(&b1, wrong, ip).await.unwrap(),
        LoginResult::Invalid
    );
    assert_eq!(
        ok(auth.email_code_login(&b1, &code, ip).await.unwrap()).id,
        ada.id
    );
    assert_eq!(
        auth.email_code_login(&b1, &code, ip).await.unwrap(),
        LoginResult::Invalid
    );
    assert!(matches!(
        auth.email_link_login(Some(&b1), &token).await.unwrap(),
        LinkResult::Invalid
    ));

    // The link in its own browser signs in once.
    let b2 = browser();
    auth.request_email_signin("ada@example.org", &b2, Some("192.0.2.2"))
        .await
        .unwrap();
    let sent = take(&auth, &mail).await;
    let token = sent[0].data["link"]
        .as_str()
        .unwrap()
        .split_once("token=")
        .unwrap()
        .1
        .to_string();
    assert!(matches!(
        auth.email_link_login(Some(&b2), &token).await.unwrap(),
        LinkResult::Ok(LoginResult::Ok(_))
    ));
    assert!(matches!(
        auth.email_link_login(Some(&b2), &token).await.unwrap(),
        LinkResult::Invalid
    ));

    // Five wrong codes void an emailed sign-in, even the right code after.
    let b3 = browser();
    auth.request_email_signin("ada@example.org", &b3, Some("192.0.2.3"))
        .await
        .unwrap();
    let code = take(&auth, &mail).await[0].data["code"]
        .as_str()
        .unwrap()
        .to_string();
    let wrong = if code == "999999" { "888888" } else { "999999" };
    for _ in 0..5 {
        auth.email_code_login(&b3, wrong, Some("192.0.2.3"))
            .await
            .unwrap();
    }
    assert_eq!(
        auth.email_code_login(&b3, &code, Some("192.0.2.3"))
            .await
            .unwrap(),
        LoginResult::Invalid
    );
    // Three emailed sign-ins per account per window: the fourth is
    // quietly dropped and the account request hold is on record.
    let b4 = browser();
    auth.request_email_signin("ada@example.org", &b4, Some("198.51.100.4"))
        .await
        .unwrap();
    let sent = take(&auth, &mail).await;
    assert_eq!(sent.len(), 1, "only the owner's notice: {sent:?}");
    assert_eq!(sent[0].template, "sign_in_hold");
    assert_eq!(sent[0].data["reason"], reason::ACCOUNT_REQUESTS);
    let held = query_i64(
        t.users(),
        "SELECT count(*) FROM engine_auth_holds WHERE key = 'email:ada@example.org'
         AND reason = 'account_requests'",
    )
    .await
    .unwrap();
    assert_eq!(held, 1);
    exec_sql(t.users(), "DELETE FROM engine_auth_holds")
        .await
        .unwrap();
    exec_sql(t.users(), "DELETE FROM engine_auth_events")
        .await
        .unwrap();

    // Failed passwords spread over many networks still add up on the
    // account; the hold has a reason code, the owner hears once, and the
    // password waits while the emailed code still works (step up).
    for i in 0..5 {
        let r = auth
            .login("ada@example.org", "wrong", Some(&format!("203.0.113.{i}")))
            .await
            .unwrap();
        assert_eq!(r, LoginResult::Invalid);
    }
    assert_eq!(
        auth.login(
            "ada@example.org",
            "a long enough password",
            Some("203.0.113.99")
        )
        .await
        .unwrap(),
        LoginResult::Limited
    );
    assert_eq!(
        auth.account_hold("ada@example.org")
            .await
            .unwrap()
            .as_deref(),
        Some(reason::ACCOUNT_FAILURES)
    );
    let sent = take(&auth, &mail).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].template, "sign_in_hold");
    assert_eq!(sent[0].data["reason"], reason::ACCOUNT_FAILURES);
    auth.login("ada@example.org", "wrong", Some("203.0.113.100"))
        .await
        .unwrap();
    assert!(take(&auth, &mail).await.is_empty(), "told once per hold");
    let b5 = browser();
    auth.request_email_signin("ada@example.org", &b5, Some("203.0.113.101"))
        .await
        .unwrap();
    let code = take(&auth, &mail).await[0].data["code"]
        .as_str()
        .unwrap()
        .to_string();
    ok(auth
        .email_code_login(&b5, &code, Some("203.0.113.101"))
        .await
        .unwrap());

    // The third hold in a day is a hold for review: no emailed codes
    // (a "use your passkey" message instead), no passwords.
    for _ in 0..2 {
        exec_sql(
            t.users(),
            "UPDATE engine_auth_holds SET until = now() - interval '1 minute'",
        )
        .await
        .unwrap();
        assert_eq!(
            auth.login("ada@example.org", "wrong", Some("203.0.113.102"))
                .await
                .unwrap(),
            LoginResult::Limited
        );
    }
    assert_eq!(
        auth.account_hold("ada@example.org")
            .await
            .unwrap()
            .as_deref(),
        Some(reason::REVIEW)
    );
    take(&auth, &mail).await;
    let b6 = browser();
    auth.request_email_signin("ada@example.org", &b6, Some("203.0.113.103"))
        .await
        .unwrap();
    let sent = take(&auth, &mail).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].data["passkey_only"], true);
    assert!(sent[0].data.get("code").is_none());

    // A network over its failure limit is held for every account.
    exec_sql(t.users(), "DELETE FROM engine_auth_holds")
        .await
        .unwrap();
    for i in 0..30 {
        auth.login(&format!("x{i}@example.org"), "wrong", Some("2001:db8::"))
            .await
            .unwrap();
    }
    assert_eq!(
        auth.login("someone@example.org", "wrong", Some("2001:db8::"))
            .await
            .unwrap(),
        LoginResult::Limited
    );
    let net = query_text(
        t.users(),
        "SELECT reason FROM engine_auth_holds WHERE key = 'ip:2001:db8::'",
    )
    .await
    .unwrap();
    assert_eq!(net, reason::NETWORK_FAILURES);
    t.cleanup().await;
}

/// The try limit holds even when guesses race: each guess takes its own
/// numbered try, and a try past [`CODE_TRIES`] is refused before the code
/// is compared, so many guesses sent at once cannot outrun the limit.
#[tokio::test(flavor = "multi_thread")]
async fn emailed_code_tries_cannot_be_raced_past_the_limit() {
    use engine_auth::signin::CODE_TRIES;
    let Some(mut t) = TestDb::create("auth_signin_race").await else {
        return;
    };
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let app = t.request_pools().await.unwrap();
    let mail = Arc::new(MemoryNotifier::default());
    let cfg = AuthConfig {
        admin_passkeys: 0,
        ..Default::default()
    };
    let auth = Auth::new(app.clone(), cfg, "Test", ORIGIN, mail.clone());
    auth.create_user(
        "grace@example.org",
        "Grace",
        None,
        &[],
        &engine_lifecycle::Actor::system("test"),
    )
    .await
    .unwrap();
    let b = browser();
    auth.request_email_signin("grace@example.org", &b, Some("192.0.2.9"))
        .await
        .unwrap();
    let sent = take(&auth, &mail).await;
    assert_eq!(sent.len(), 1, "a code was sent");
    let code = sent[0].data["code"].as_str().unwrap().to_string();
    // Every try already taken by guesses still in flight (their wrong
    // answers not yet counted back): the right code is now one try too many.
    exec_sql(
        t.users(),
        &format!("UPDATE engine_email_signins SET attempts = {CODE_TRIES}"),
    )
    .await
    .unwrap();
    assert_eq!(
        auth.email_code_login(&b, &code, Some("192.0.2.9"))
            .await
            .unwrap(),
        LoginResult::Invalid
    );
    let left = query_i64(t.users(), "SELECT count(*) FROM engine_email_signins")
        .await
        .unwrap();
    assert_eq!(left, 0, "the spent sign-in is void");
    t.cleanup().await;
}

/// A browser that asks again for another address before the first answer
/// is armed: the first address's code must not arm the newer request (the
/// follow-up only arms the row still asked for its own address).
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_request_in_the_same_browser_is_not_armed_by_an_older_one() {
    let Some(mut t) = TestDb::create("auth_signin_rearm").await else {
        return;
    };
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let app = t.request_pools().await.unwrap();
    let mail = Arc::new(MemoryNotifier::default());
    let cfg = AuthConfig {
        admin_passkeys: 0,
        ..Default::default()
    };
    let auth = Auth::new(app.clone(), cfg, "Test", ORIGIN, mail.clone());
    auth.create_user(
        "hedy@example.org",
        "Hedy",
        None,
        &[],
        &engine_lifecycle::Actor::system("test"),
    )
    .await
    .unwrap();
    let (b, ip) = (browser(), Some("192.0.2.20"));
    auth.request_email_signin("hedy@example.org", &b, ip)
        .await
        .unwrap();
    // Before the first follow-up has run (it waits a moment).
    auth.request_email_signin("nobody@example.org", &b, ip)
        .await
        .unwrap();
    // The older follow-up finds its request replaced: it arms nothing and
    // mails nothing. (On a slow machine it may run before the second
    // request; then that request voids it.) No code of Hedy's works here.
    for m in take(&auth, &mail).await {
        let code = m.data["code"].as_str().unwrap().to_string();
        assert_eq!(
            auth.email_code_login(&b, &code, ip).await.unwrap(),
            LoginResult::Invalid
        );
    }
    let armed = query_i64(
        t.users(),
        "SELECT count(*) FROM engine_email_signins WHERE user_id IS NOT NULL",
    )
    .await
    .unwrap();
    assert_eq!(armed, 0, "the browser now asks for another address");
    let email = query_text(t.users(), "SELECT email FROM engine_email_signins")
        .await
        .unwrap();
    assert_eq!(email, "email:nobody@example.org");
    t.cleanup().await;
}
