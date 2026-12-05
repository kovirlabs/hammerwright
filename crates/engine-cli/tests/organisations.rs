//! Organisations and teams through the account pages, as browsers use
//! them: an account creates an organisation, invites two people by email
//! (the invitation mail goes through the `mail.send` job), one creates
//! their account from the link and the other signs in to accept; the owner
//! makes a member an admin and hands the organisation over; the old owner
//! leaves. Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.

#![cfg(all(feature = "testing", feature = "app", feature = "organisations"))]

use std::path::{Path, PathBuf};

use engine_cli::testing::{PASSWORD, TestApp};

fn example(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples")
        .join(name)
}

/// The invitation (or other account) link in the latest mail to `to`.
fn link_in_mail(app: &TestApp, to: &str, path: &str) -> String {
    let mail = app.mail();
    mail.iter()
        .rev()
        .find(|m| m.to.contains(to))
        .and_then(|m| {
            m.text
                .split_whitespace()
                .find(|w| w.contains(path))
                .map(str::to_string)
        })
        .unwrap_or_else(|| panic!("no {path} link to {to} in {mail:#?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn organisations_invitations_roles_and_handover() {
    let Some(app) = TestApp::new(example("small-app")).start().await else {
        return;
    };

    // An account creates an organisation and owns it.
    let ada = app.client();
    let ada_user = ada.login_as(&[]).await;
    let list = ada.get("/account/organisations/").await;
    list.assert_status(200);
    let org = list
        .form("#org-create")
        .set("name", "Acme Bakery")
        .submit()
        .await;
    org.assert_status(200)
        .assert_contains("Acme Bakery")
        .assert_contains("You are its owner");
    let org_path = org.url().split('?').next().unwrap().to_string();
    assert!(
        org_path.starts_with("/account/organisations/"),
        "{org_path}"
    );

    // An invitation to a new address: mailed, and its link creates the
    // account and joins (registration is closed on this site).
    let page = ada.get(&org_path).await;
    page.form("#org-invite")
        .set("email", "Grace@Example.org")
        .submit()
        .await
        .assert_status(200)
        .assert_contains("The invitation was sent");
    let ran = app.run_jobs().await;
    assert!(ran.failed.is_empty(), "{ran:?}");
    let link = link_in_mail(&app, "grace@example.org", "/account/invitation/");
    let grace = app.client();
    let offer = grace.get(&link).await;
    offer.assert_status(200).assert_contains("Acme Bakery");
    let joined = offer
        .form("#org-create-account")
        .set("name", "Grace")
        .set("password", PASSWORD)
        .submit()
        .await;
    joined
        .assert_status(200)
        .assert_contains("You joined the organisation");
    assert!(joined.url().starts_with(&org_path), "{}", joined.url());
    // A member sees the members but does not manage them.
    assert!(joined.select_text("#org-invite").is_empty());
    // The link was used up.
    grace.get(&link).await.assert_status(404);

    // An invitation to an existing account: sign in from the link, then
    // join.
    let bob_user = app.create_user("bob@example.org", &[]).await;
    ada.get(&org_path)
        .await
        .form("#org-invite")
        .set("email", "bob@example.org")
        .submit()
        .await
        .assert_status(200);
    app.run_jobs().await;
    let link = link_in_mail(&app, "bob@example.org", "/account/invitation/");
    let bob = app.client();
    let offer = bob.get(&link).await;
    offer.assert_status(200);
    let sign_in = offer
        .html()
        .select("a[href^=\"/account/login/\"]")
        .first()
        .and_then(|a| a.attr("href"))
        .map(str::to_string)
        .expect("a sign-in link");
    assert!(
        sign_in.contains("next=/account/invitation/"),
        "the sign-in link returns to the invitation: {sign_in}"
    );
    // Bob signs in with his passkey from that link and lands back on the
    // invitation.
    let back = bob.sign_in_at(&sign_in, "bob@example.org").await;
    back.assert_status(200);
    assert!(
        back.url().starts_with("/account/invitation/"),
        "{}",
        back.url()
    );
    back.form("#org-join")
        .submit()
        .await
        .assert_status(200)
        .assert_contains("You joined the organisation");

    // Someone else's organisation is not there for a non-member.
    let eve = app.client();
    eve.login_as(&[]).await;
    eve.get(&org_path).await.assert_status(404);

    // The owner makes Grace an admin, then offers her the organisation.
    let page = ada.get(&org_path).await;
    let grace_id = page
        .html()
        .select("form[id^=\"org-role-\"]")
        .iter()
        .filter_map(|f| f.attr("id"))
        .filter_map(|id| id.strip_prefix("org-role-"))
        .find(|id| *id != bob_user.id.to_string())
        .map(str::to_string)
        .expect("a member's role form");
    page.form(&format!("#org-role-{grace_id}"))
        .set("role", "admin")
        .submit()
        .await
        .assert_status(200)
        .assert_contains("The role was changed");
    let page = ada.get(&org_path).await;
    page.form("#org-handover")
        .set("member", &grace_id)
        .submit()
        .await
        .assert_status(200)
        .assert_contains("waiting for them to accept");
    app.run_jobs().await;
    let link = link_in_mail(&app, "grace@example.org", "/account/organisations/");
    assert!(link.ends_with(&org_path), "{link}");
    let mine = grace.get(&org_path).await;
    mine.form("#org-accept-handover")
        .submit()
        .await
        .assert_status(200)
        .assert_contains("You are now the owner");

    // Ada is an admin now; she can leave (an owner can't).
    let page = ada.get(&org_path).await;
    page.assert_contains("<strong>Admin</strong>");
    assert!(page.select_text("#org-handover").is_empty());
    page.form("#org-leave")
        .submit()
        .await
        .assert_status(200)
        .assert_contains("You left the organisation");
    ada.get(&org_path).await.assert_status(404);
    let _ = ada_user;
}
