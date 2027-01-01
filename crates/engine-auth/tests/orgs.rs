//! The organisation rules on a real database: who manages what, what an
//! invitation link allows, and the owner hand-over. Needs
//! ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(feature = "organisations")]

use std::sync::Arc;

use engine_auth::notify::MemoryNotifier;
use engine_auth::orgs::Subscriber;
use engine_auth::{Auth, AuthConfig, AuthError, User};
use engine_db::testing::TestDb;

fn config(extra: &str) -> AuthConfig {
    let t: toml::Table = toml::from_str(&format!(
        "[organisations]\nroles = [\"member\", \"viewer\"]\nmax_invitations_per_hour = 3\n{extra}"
    ))
    .unwrap();
    AuthConfig::from_site(Some(&t)).unwrap()
}

fn invalid(r: Result<impl std::fmt::Debug, AuthError>, field: &str) {
    match r {
        Err(AuthError::Invalid(errs)) => assert_eq!(errs[0].0, field, "{errs:?}"),
        other => panic!("expected `{field}` refused, got {other:?}"),
    }
}

/// The token of the latest invitation mailed to `to`.
fn token(mail: &MemoryNotifier, to: &str) -> String {
    let sent = mail.sent.lock().unwrap();
    let m = sent
        .iter()
        .rev()
        .find(|m| m.to == to && m.template == "org_invitation")
        .unwrap_or_else(|| panic!("no invitation to {to}"));
    let link = m.data["link"].as_str().unwrap();
    link.split_once("token=").unwrap().1.to_string()
}

async fn user(auth: &Auth, email: &str) -> User {
    auth.create_user(
        email,
        "",
        Some("a long enough password"),
        &[],
        &engine_lifecycle::Actor::system("test"),
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn members_invitations_and_handover() {
    let Some(mut t) = TestDb::create("orgs_rules").await else {
        return;
    };
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let mail = Arc::new(MemoryNotifier::default());
    // As the request role: row-level security filters every query.
    let app = t.request_pools().await.unwrap();
    let auth = Auth::new(
        app.clone(),
        config(""),
        "Test",
        "http://localhost",
        mail.clone(),
    );
    let owner = user(&auth, "owner@example.org").await;
    let admin = user(&auth, "admin@example.org").await;
    let member = user(&auth, "member@example.org").await;
    let outsider = user(&auth, "outsider@example.org").await;

    invalid(auth.create_organisation(&owner, "  ").await, "name");
    let org = auth.create_organisation(&owner, " Acme ").await.unwrap();
    assert_eq!(org.name, "Acme");
    assert_eq!(
        auth.org_role(org.id, owner.id).await.unwrap().as_deref(),
        Some("owner")
    );

    // Invitations: only managers send them, only the owner invites admins,
    // a known role only, never `owner`.
    invalid(
        auth.invite(org.id, &outsider, "x@example.org", None).await,
        "organisation",
    );
    invalid(
        auth.invite(org.id, &owner, "x@example.org", Some("owner"))
            .await,
        "role",
    );
    invalid(
        auth.invite(org.id, &owner, "x@example.org", Some("boss"))
            .await,
        "role",
    );
    invalid(
        auth.invite(org.id, &owner, "not an address", None).await,
        "email",
    );
    let inv = auth
        .invite(org.id, &owner, "Admin@Example.org", Some("admin"))
        .await
        .unwrap();
    assert_eq!(
        (inv.email.as_str(), inv.role.as_str()),
        ("admin@example.org", "admin")
    );
    let admin_token = token(&mail, "admin@example.org");

    // The link works only for the invited address, once.
    invalid(auth.accept_invitation(&admin_token, &member).await, "token");
    auth.accept_invitation(&admin_token, &admin).await.unwrap();
    invalid(auth.accept_invitation(&admin_token, &admin).await, "token");
    assert!(auth.invitation_offer(&admin_token).await.unwrap().is_none());
    invalid(
        auth.invite(org.id, &owner, "admin@example.org", None).await,
        "email",
    );

    // An admin invites the site's roles, not admins.
    invalid(
        auth.invite(org.id, &admin, "member@example.org", Some("admin"))
            .await,
        "role",
    );
    auth.invite(org.id, &admin, "member@example.org", None)
        .await
        .unwrap();
    // Inviting again replaces the open invitation (the old link dies).
    let first = token(&mail, "member@example.org");
    auth.invite(org.id, &admin, "member@example.org", Some("viewer"))
        .await
        .unwrap();
    let second = token(&mail, "member@example.org");
    assert_eq!(auth.invitations(org.id).await.unwrap().len(), 1);
    invalid(auth.accept_invitation(&first, &member).await, "token");
    auth.accept_invitation(&second, &member).await.unwrap();
    assert_eq!(
        auth.org_role(org.id, member.id).await.unwrap().as_deref(),
        Some("viewer")
    );
    // Three invitations an hour at most here (`max_invitations_per_hour = 3`).
    assert!(matches!(
        auth.invite(org.id, &owner, "late@example.org", None).await,
        Err(AuthError::Limited)
    ));

    // A new account from an invitation: verified by the link.
    let mut t2 = TestDb::create("orgs_rules_new").await.unwrap();
    t2.migrate(&engine_auth::migrations()).await.unwrap();
    let app2 = t2.request_pools().await.unwrap();
    let auth2 = Auth::new(
        app2.clone(),
        config(""),
        "Test",
        "http://localhost",
        mail.clone(),
    );
    let o2 = user(&auth2, "o2@example.org").await;
    let org2 = auth2.create_organisation(&o2, "Two").await.unwrap();
    auth2
        .invite(org2.id, &o2, "new@example.org", None)
        .await
        .unwrap();
    let tok = token(&mail, "new@example.org");
    let offer = auth2.invitation_offer(&tok).await.unwrap().unwrap();
    assert_eq!(
        (offer.org_name.as_str(), offer.role.as_str()),
        ("Two", "member")
    );
    invalid(
        auth2.accept_invitation_new(&tok, "New", "short").await,
        "password",
    );
    let (made, joined) = auth2
        .accept_invitation_new(&tok, "New", "a long enough password")
        .await
        .unwrap();
    assert!(made.email_verified && made.roles.is_empty());
    assert_eq!(joined.id, org2.id);

    // Roles: only the owner makes or unmakes admins; nobody changes the
    // owner's role.
    invalid(
        auth.set_org_role(org.id, &admin, member.id, "admin").await,
        "role",
    );
    auth.set_org_role(org.id, &admin, member.id, "member")
        .await
        .unwrap();
    invalid(
        auth.set_org_role(org.id, &admin, owner.id, "member").await,
        "role",
    );
    invalid(
        auth.set_org_role(org.id, &owner, member.id, "owner").await,
        "role",
    );
    invalid(
        auth.remove_member(org.id, &member, admin.id).await,
        "organisation",
    );
    invalid(auth.remove_member(org.id, &admin, owner.id).await, "member");
    invalid(auth.remove_member(org.id, &owner, owner.id).await, "member");

    // Subscriptions: a person's own; an organisation's, its owner and
    // admins, never a member.
    assert!(
        auth.may_manage_subscription(&member, Subscriber::Person(member.id))
            .await
            .unwrap()
    );
    assert!(
        !auth
            .may_manage_subscription(&member, Subscriber::Person(owner.id))
            .await
            .unwrap()
    );
    assert!(
        auth.may_manage_subscription(&owner, Subscriber::Organisation(org.id))
            .await
            .unwrap()
    );
    // Boxed: this test's future is large, and a debug build's stack small.
    for (who, may) in [(&admin, true), (&member, false)] {
        let r = Box::pin(auth.may_manage_subscription(who, Subscriber::Organisation(org.id)))
            .await
            .unwrap();
        assert_eq!(r, may);
    }

    // The hand-over: offered by the owner to a member, accepted by that
    // member only; the old owner stays as an admin.
    invalid(
        auth.offer_handover(org.id, &admin, member.id).await,
        "member",
    );
    invalid(
        auth.offer_handover(org.id, &owner, outsider.id).await,
        "member",
    );
    auth.offer_handover(org.id, &owner, member.id)
        .await
        .unwrap();
    assert!(
        mail.sent
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.template == "org_handover" && m.to == "member@example.org")
    );
    invalid(auth.accept_handover(org.id, &admin).await, "organisation");
    // The member declines; a new offer goes to the admin, who takes it.
    auth.cancel_handover(org.id, &member).await.unwrap();
    invalid(auth.accept_handover(org.id, &member).await, "organisation");
    auth.offer_handover(org.id, &owner, admin.id).await.unwrap();
    // An offer to someone who leaves lapses.
    auth.remove_member(org.id, &admin, admin.id).await.unwrap();
    assert_eq!(
        auth.organisation(org.id)
            .await
            .unwrap()
            .unwrap()
            .handover_to,
        None
    );
    auth.offer_handover(org.id, &owner, member.id)
        .await
        .unwrap();
    auth.accept_handover(org.id, &member).await.unwrap();
    let roles: Vec<(i64, String)> = auth
        .members(org.id)
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.user_id, m.role))
        .collect();
    assert_eq!(
        roles,
        [(member.id, "owner".into()), (owner.id, "admin".into())]
    );
    assert!(
        auth.may_manage_subscription(&member, Subscriber::Organisation(org.id))
            .await
            .unwrap()
    );
    // The old owner, now an admin, can leave.
    auth.remove_member(org.id, &owner, owner.id).await.unwrap();
    let mine = auth.organisations_of(member.id).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].role, "owner");
    assert!(auth.organisations_of(owner.id).await.unwrap().is_empty());
    drop(auth);
    drop(auth2);
    app.close().await;
    app2.close().await;
    t.cleanup().await;
    t2.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn staff_only_creation_and_the_per_account_limit() {
    let Some(mut t) = TestDb::create("orgs_creation").await else {
        return;
    };
    t.migrate(&engine_auth::migrations()).await.unwrap();
    // As the request role: row-level security filters every query.
    let app = t.request_pools().await.unwrap();
    let auth = Auth::new(
        app.clone(),
        config("creation = \"staff\"\nmax_per_account = 1"),
        "Test",
        "http://localhost",
        Arc::new(MemoryNotifier::default()),
    );
    let staff = auth
        .create_user(
            "staff@example.org",
            "",
            None,
            &["admin".into()],
            &engine_lifecycle::Actor::system("test"),
        )
        .await
        .unwrap();
    let visitor = user(&auth, "visitor@example.org").await;
    assert!(!auth.may_create_organisation(&visitor));
    invalid(auth.create_organisation(&visitor, "Mine").await, "name");
    auth.create_organisation(&staff, "One").await.unwrap();
    invalid(auth.create_organisation(&staff, "Two").await, "name");
    drop(auth);
    app.close().await;
    t.cleanup().await;
}
