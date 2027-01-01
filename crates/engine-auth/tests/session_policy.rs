//! Second factors and session limits per role (`engine_auth::sessions`),
//! and ending sessions. Needs ENGINE_TEST_DATABASE_URL; skipped otherwise.
//! With ENGINE_TEST_USERS_DATABASE=1 the accounts are in a second database.
#![cfg(feature = "roles")]

use std::sync::Arc;

use engine_auth::notify::MemoryNotifier;
use engine_auth::policy::ProviderStep;
use engine_auth::webauthn::softkey::SoftKey;
use engine_auth::{
    Auth, AuthConfig, AuthError, LoginResult, Proof, Session, SessionPolicy, SignedBy, Stage, User,
    totp,
};
use engine_db::testing::{TestDb, exec_sql, query_i64, query_text};
use engine_lifecycle::Actor;

const ORIGIN: &str = "http://localhost:4400";
const PW: &str = "a long enough password 1";
const PRIVILEGED: [&str; 3] = ["super_admin", "admin", "developer"];

/// Two nodes of one site.
async fn setup(name: &str) -> Option<(TestDb, Auth, Auth)> {
    let mut t = TestDb::create(name).await?;
    t.migrate(&engine_lifecycle::migrations()).await.unwrap();
    t.migrate(&engine_auth::migrations()).await.unwrap();
    let pools = t.request_pools().await.unwrap();
    let node = || {
        let cfg = AuthConfig {
            site_key: Some(engine_auth::sitekey::SiteKey::from_text(&"k".repeat(40)).unwrap()),
            ..Default::default()
        };
        let notifier = Arc::new(MemoryNotifier::default());
        Auth::new(pools.clone(), cfg, "Test", ORIGIN, notifier)
    };
    let (a, b) = (node(), node());
    Some((t, a, b))
}

async fn user(auth: &Auth, name: &str, role: &str) -> User {
    let roles: Vec<String> = Some(role.to_string())
        .filter(|r| !r.is_empty())
        .into_iter()
        .collect();
    let email = format!("{name}@example.org");
    auth.create_user(&email, "", Some(PW), &roles, &Actor::system("test"))
        .await
        .unwrap()
}

async fn again(auth: &Auth, u: &User) -> User {
    auth.user(u.id).await.unwrap().unwrap()
}

async fn key(auth: &Auth, u: &User) -> SoftKey {
    let mut k = SoftKey::new();
    let opts = auth.passkey_creation_options(u).await.unwrap();
    auth.add_passkey(u, &k.create(&opts, ORIGIN), "", &Actor::system("test"))
        .await
        .unwrap();
    k
}

/// What a sign-in gives: its token.
async fn sign_in(auth: &Auth, u: &User, by: SignedBy, totp: bool) -> String {
    let stage = auth.stage_after(u, by, totp).await.unwrap();
    auth.start_session_with(u.id, stage, (by, totp), None, "test")
        .await
        .unwrap()
}

async fn stage(auth: &Auth, token: &str) -> Option<Stage> {
    auth.session(token).await.unwrap().map(|s| s.stage)
}

/// An administrator's session with a passkey checked just now.
async fn fresh(auth: &Auth, name: &str, role: &str) -> (User, SoftKey, String, Session) {
    let u = user(auth, name, role).await;
    let mut k = key(auth, &u).await;
    let token = auth
        .start_session(u.id, Stage::Full, SignedBy::Passkey, None, "test")
        .await
        .unwrap();
    let s = auth.session(&token).await.unwrap().unwrap();
    let opts = auth.confirm_options(u.id).await.unwrap();
    let answer = k.get(&opts, ORIGIN);
    assert!(
        auth.recheck(&s, Proof::Passkey(&answer), None)
            .await
            .unwrap()
    );
    let s = auth.session(&token).await.unwrap().unwrap();
    (u, k, token, s)
}

fn actor() -> Actor {
    Actor::admin("root@example.org", "test".into())
}

fn required() -> SessionPolicy {
    SessionPolicy {
        second_factor: true,
        ..Default::default()
    }
}

fn refused(r: Result<(), AuthError>, field: &str) -> bool {
    matches!(r, Err(AuthError::Invalid(e)) if e.iter().any(|(f, _)| f == field))
}

async fn passwords(auth: &[&Auth], on: bool) {
    auth[0].set_passwords(on, on, &actor()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn each_role_with_each_way_to_sign_in() {
    let Some((t, auth, other)) = setup("auth_second_factor").await else {
        return;
    };
    passwords(&[&auth], true).await;
    let (_, _, _, root) = fresh(&auth, "root", "super_admin").await;
    use SignedBy::{Added, Email, Passkey, Password, Provider};
    let methods = [Password, Email, Provider];
    for role in ["editor", "contributor", "member", ""] {
        let bare = user(&auth, &format!("bare{role}"), role).await;
        let keyed = user(&auth, &format!("keyed{role}"), role).await;
        key(&auth, &keyed).await;
        let keyed = again(&auth, &keyed).await;
        let coded = user(&auth, &format!("coded{role}"), role).await;
        let secret = totp::new_secret();
        let code = totp::code_at(&secret, totp::current_step()).unwrap();
        assert!(
            auth.enable_totp(coded.id, &secret, &code, &Actor::system("test"))
                .await
                .unwrap()
        );
        let coded = again(&auth, &coded).await;

        // Off: as before.
        let mut before = Vec::new();
        for by in methods {
            for u in [&bare, &keyed] {
                let token = sign_in(&auth, u, by, false).await;
                assert_eq!(
                    stage(&auth, &token).await,
                    Some(Stage::Full),
                    "{role} {by:?}"
                );
                before.push(token);
            }
            let token = sign_in(&auth, &coded, by, false).await;
            assert_eq!(stage(&auth, &token).await, Some(Stage::Totp));
            let token = sign_in(&auth, &coded, by, true).await;
            assert_eq!(stage(&auth, &token).await, Some(Stage::Full));
        }

        // Required: the sessions there are owe it at their next request, on
        // the other node too, and none counts as a fresh check.
        let name = if role.is_empty() { "member" } else { role };
        auth.set_session_policy(&root, name, required(), &actor())
            .await
            .unwrap();
        for token in &before {
            let s = other.session(token).await.unwrap().unwrap();
            assert_eq!(s.stage, Stage::Passkey, "{role}");
            assert!(!s.is_full() && !s.checked_within(60));
            assert_eq!(s.may_enrol(), s.user.id == bare.id);
        }
        for by in methods {
            for (u, totp, want) in [
                (&bare, false, Stage::Passkey),
                (&keyed, false, Stage::Passkey),
                (&coded, false, Stage::Totp),
                // The code answers it after a password only.
                (
                    &coded,
                    true,
                    if by == Password {
                        Stage::Full
                    } else {
                        Stage::Passkey
                    },
                ),
            ] {
                let token = sign_in(&auth, u, by, totp).await;
                assert_eq!(stage(&other, &token).await, Some(want), "{role} {by:?}");
                // Also one that a node of the release before started full.
                let old = auth
                    .start_session_with(u.id, Stage::Full, (by, totp), None, "test")
                    .await
                    .unwrap();
                assert_eq!(stage(&other, &old).await, Some(want), "{role} {by:?}");
            }
            let step = auth.provider_step(&bare).await.unwrap();
            assert_eq!(step, ProviderStep::Session(Stage::Passkey));
        }
        for by in [Passkey, Added] {
            let token = sign_in(&auth, &keyed, by, false).await;
            assert_eq!(stage(&auth, &token).await, Some(Stage::Full));
        }
        // A recovery code with no passkey left: add one.
        let token = sign_in(&auth, &bare, Passkey, false).await;
        assert_eq!(stage(&auth, &token).await, Some(Stage::Passkey));

        // Passwords off: a password and a code answer it no longer.
        let token = sign_in(&auth, &coded, Password, true).await;
        assert_eq!(stage(&auth, &token).await, Some(Stage::Full));
        passwords(&[&auth], false).await;
        assert_eq!(stage(&auth, &token).await, Some(Stage::Passkey), "{role}");
        passwords(&[&auth], true).await;

        // Off again: the sessions from before are as they were.
        let off = SessionPolicy::default();
        auth.set_session_policy(&root, name, off, &actor())
            .await
            .unwrap();
        assert_eq!(stage(&other, &before[0]).await, Some(Stage::Full));
    }

    // Privileged accounts: their own rule, whatever the content roles ask.
    for role in PRIVILEGED {
        let u = user(&auth, role, role).await;
        let half = ProviderStep::NoPasskey;
        assert_eq!(auth.provider_step(&u).await.unwrap(), half);
        for by in methods {
            let token = auth
                .start_session(u.id, Stage::Full, by, None, "test")
                .await
                .unwrap();
            assert_eq!(stage(&auth, &token).await, None, "{role} {by:?}");
            let token = auth
                .start_session(u.id, Stage::Passkey, by, None, "test")
                .await
                .unwrap();
            let s = auth.session(&token).await.unwrap().unwrap();
            assert!(!s.may_enrol(), "{role}");
            let r = auth.enrol_passkey(&s, "{}", "").await;
            assert!(matches!(r, Err(AuthError::NotFound)));
        }
    }
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_half_session_adds_the_first_factor() {
    let Some((t, auth, other)) = setup("auth_enrol").await else {
        return;
    };
    passwords(&[&auth], true).await;
    let (_, _, _, root) = fresh(&auth, "root", "super_admin").await;
    auth.set_session_policy(&root, "editor", required(), &actor())
        .await
        .unwrap();

    // A passkey: good for the policy, no proof for a privileged role later.
    let ed = user(&auth, "ed", "editor").await;
    let half = sign_in(&auth, &ed, SignedBy::Email, false).await;
    let s = other.session(&half).await.unwrap().unwrap();
    assert!(s.may_enrol() && !auth.may_enrol_totp(&s).await.unwrap());
    let mut k = SoftKey::new();
    let opts = auth.passkey_creation_options(&s.user).await.unwrap();
    auth.enrol_passkey(&s, &k.create(&opts, ORIGIN), "")
        .await
        .unwrap();
    // The same half session can't add another: now it owes this one.
    let s = other.session(&half).await.unwrap().unwrap();
    assert!(!s.may_enrol() && s.stage == Stage::Passkey);
    let added = auth
        .start_session(ed.id, Stage::Full, SignedBy::Added, None, "test")
        .await
        .unwrap();
    assert!(!auth.session(&added).await.unwrap().unwrap().proved);
    assert_eq!(stage(&auth, &added).await, Some(Stage::Full));
    let opts = auth.passkey_step_options(&s).await.unwrap();
    let answer = k.get(&opts, ORIGIN);
    let r = auth
        .finish_passkey_step(&s, Proof::Passkey(&answer), None)
        .await;
    assert!(matches!(r.unwrap(), LoginResult::Ok(u) if u.id == ed.id));
    let q = format!(
        "UPDATE engine_user_roles SET role = 'admin' WHERE user_id = {}",
        ed.id
    );
    exec_sql(t.users(), &q).await.unwrap();
    assert_eq!(stage(&auth, &added).await, None);

    // TOTP: only after the password.
    let ann = user(&auth, "ann", "editor").await;
    let half = sign_in(&auth, &ann, SignedBy::Password, false).await;
    let s = auth.session(&half).await.unwrap().unwrap();
    assert!(auth.may_enrol_totp(&s).await.unwrap());
    let secret = totp::new_secret();
    let code = totp::code_at(&secret, totp::current_step()).unwrap();
    assert!(
        auth.enable_totp_in(&s, &secret, &code, &Actor::system("test"))
            .await
            .unwrap()
    );
    // Another of its sessions owes the code before anything else.
    let old = auth
        .start_session(ann.id, Stage::Full, SignedBy::Password, None, "test")
        .await
        .unwrap();
    assert_eq!(stage(&other, &old).await, Some(Stage::Totp));
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_apply_to_the_sessions_there_are() {
    let Some((t, auth, other)) = setup("auth_session_limits").await else {
        return;
    };
    let (_, _, _, root) = fresh(&auth, "root", "super_admin").await;
    let set = async |role: &str, p: SessionPolicy| {
        auth.set_session_policy(&root, role, p, &actor())
            .await
            .unwrap()
    };
    let start = async |node: &Auth, u: &User| sign_in(node, u, SignedBy::Email, false).await;
    let ed = user(&auth, "ed", "editor").await;
    let mut tokens = Vec::new();
    for node in [&auth, &other, &auth, &other] {
        tokens.push(start(node, &ed).await);
    }
    let live = async |tokens: &[String]| {
        let mut v = Vec::new();
        for token in tokens {
            let (a, b) = (stage(&auth, token).await, stage(&other, token).await);
            assert_eq!(a, b, "both nodes agree");
            v.push(a.is_some());
        }
        v
    };
    assert_eq!(live(&tokens).await, [true; 4]);
    let max = |n| SessionPolicy {
        max_sessions: Some(n),
        ..Default::default()
    };
    set("editor", max(2)).await;
    assert_eq!(live(&tokens).await, [false, false, true, true]);
    let ed_now = again(&auth, &ed).await;
    assert_eq!(auth.sessions_of(&ed_now, None).await.unwrap().len(), 2);
    // A new one ends the oldest, for good.
    tokens.push(start(&other, &ed).await);
    assert_eq!(live(&tokens).await, [false, false, false, true, true]);
    set("editor", SessionPolicy::default()).await;
    assert_eq!(live(&tokens).await, [false, false, false, true, true]);

    // Idle and total time, by the database's own rows.
    let sql = async |q: &str| {
        let q = q.replace("ED", &ed.id.to_string());
        exec_sql(t.users(), &q).await.unwrap()
    };
    let idle = SessionPolicy {
        idle_minutes: Some(10),
        ..Default::default()
    };
    sql("UPDATE engine_sessions SET last_seen_at = now() - interval '11 minutes' WHERE user_id = ED")
        .await;
    set("editor", idle).await;
    assert_eq!(live(&tokens[3..]).await, [false, false]);
    // Reading an ended session doesn't make it a used one.
    assert_eq!(live(&tokens[3..]).await, [false, false]);
    set("editor", SessionPolicy::default()).await;
    assert_eq!(live(&tokens[3..]).await, [true, true]);
    let life = SessionPolicy {
        session_minutes: Some(30),
        ..Default::default()
    };
    sql("UPDATE engine_sessions SET created_at = now() - interval '31 minutes' WHERE user_id = ED")
        .await;
    set("editor", life).await;
    assert_eq!(live(&tokens[3..]).await, [false, false]);

    // An account without a role follows the members' rules.
    let nobody = user(&auth, "nobody", "").await;
    let theirs = [start(&auth, &nobody).await, start(&auth, &nobody).await];
    set("member", max(1)).await;
    assert_eq!(live(&theirs).await, [false, true]);

    // Two sign-ins at once on two nodes: one is left.
    let (x, y) = tokio::join!(start(&auth, &nobody), start(&other, &nobody));
    let left = live(&[x, y]).await;
    assert_eq!(left.iter().filter(|l| **l).count(), 1, "{left:?}");
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn who_may_change_what_and_the_last_administrator_stays() {
    let Some((t, auth, _)) = setup("auth_policy_rights").await else {
        return;
    };
    let (root, mut root_key, root_token, s) = fresh(&auth, "root", "super_admin").await;
    let (_, _, _, admin) = fresh(&auth, "admin", "admin").await;
    let ed = user(&auth, "ed", "editor").await;
    let ed_token = sign_in(&auth, &ed, SignedBy::Email, false).await;
    let ed_session = auth.session(&ed_token).await.unwrap().unwrap();
    let set = async |s: &Session, role: &str, p: SessionPolicy| {
        auth.set_session_policy(s, role, p, &actor()).await
    };
    let tight = SessionPolicy {
        session_minutes: Some(15),
        idle_minutes: Some(5),
        max_sessions: Some(1),
        ..Default::default()
    };
    assert!(refused(
        set(&ed_session, "editor", required()).await,
        "role"
    ));
    for role in PRIVILEGED {
        assert!(refused(set(&admin, role, tight).await, "role"), "{role}");
        let r = set(&s, role, required()).await;
        assert!(refused(r, "second_factor"), "{role}");
        // Nor through the database.
        let q = format!("UPDATE engine_roles SET second_factor = true WHERE name = '{role}'");
        assert!(exec_sql(t.users(), &q).await.is_err());
    }
    assert!(matches!(
        set(&s, "nothing", tight).await,
        Err(AuthError::NotFound)
    ));
    // The host's limits (12 hours, 120 minutes) can't be passed.
    for (field, p) in [
        ("session_minutes", (Some(721), None, None)),
        ("session_minutes", (Some(14), None, None)),
        ("idle_minutes", (None, Some(121), None)),
        ("idle_minutes", (None, Some(4), None)),
        ("max_sessions", (None, None, Some(0))),
        ("max_sessions", (None, None, Some(51))),
    ] {
        let p = SessionPolicy {
            second_factor: false,
            session_minutes: p.0,
            idle_minutes: p.1,
            max_sessions: p.2,
        };
        assert!(refused(set(&s, "editor", p).await, field), "{p:?}");
    }

    // A stale check, or one with a recovery code, is not enough.
    let stale = "UPDATE engine_sessions SET checked_at = now() - interval '6 minutes'";
    exec_sql(t.users(), stale).await.unwrap();
    let old = auth.session(&root_token).await.unwrap().unwrap();
    assert!(refused(set(&old, "editor", required()).await, "credential"));
    let codes = auth
        .new_recovery_codes(root.id, &Actor::system("test"))
        .await
        .unwrap();
    assert!(
        auth.recheck(&old, Proof::Code(&codes[0]), None)
            .await
            .unwrap()
    );
    let by_code = auth.session(&root_token).await.unwrap().unwrap();
    assert!(refused(
        set(&by_code, "editor", required()).await,
        "credential"
    ));

    // Counted before it is saved; an account without a role is a member.
    user(&auth, "nobody", "").await;
    let counts = auth.enrolment().await.unwrap();
    assert_eq!(
        (counts["editor"].accounts, counts["editor"].missing),
        (1, 1)
    );
    assert_eq!(
        (counts["member"].accounts, counts["member"].missing),
        (1, 1)
    );
    assert_eq!(counts["super_admin"].missing, 0);

    // Audited with the old and new values; the same again writes nothing.
    set(&s, "editor", required()).await.unwrap();
    set(&s, "editor", required()).await.unwrap();
    set(&s, "editor", tight).await.unwrap();
    let rows = "SELECT count(*) FROM engine_audit WHERE object_type = 'session_policy'";
    assert_eq!(query_i64(&t.db, rows).await.unwrap(), 2);
    let last = "SELECT concat(actor, ' ', object_id, ' ', changes->'second_factor'->>'from', ' ',
            changes->'second_factor'->>'to', ' ', changes->'idle_minutes'->>'from', ' ',
            changes->'idle_minutes'->>'to')
        FROM engine_audit WHERE object_type = 'session_policy' ORDER BY id DESC LIMIT 1";
    let last = query_text(&t.db, last).await.unwrap();
    assert_eq!(last, "root@example.org editor true false  5");

    // The tightest policy everywhere: the only super-admin still signs in,
    // proves a passkey and takes it back.
    for role in PRIVILEGED {
        set(&s, role, tight).await.unwrap();
    }
    for role in ["contributor", "member"] {
        set(&s, role, required()).await.unwrap();
    }
    let opts = auth.passkey_request_options().await.unwrap();
    let login = auth.passkey_login(&root_key.get(&opts, ORIGIN), None).await;
    assert!(matches!(login.unwrap(), LoginResult::Ok(u) if u.id == root.id));
    let token = auth
        .start_session(root.id, Stage::Full, SignedBy::Passkey, None, "test")
        .await
        .unwrap();
    let now = auth.session(&token).await.unwrap().unwrap();
    assert!(now.is_full());
    let opts = auth.confirm_options(root.id).await.unwrap();
    let answer = root_key.get(&opts, ORIGIN);
    assert!(
        auth.recheck(&now, Proof::Passkey(&answer), None)
            .await
            .unwrap()
    );
    let now = auth.session(&token).await.unwrap().unwrap();
    set(&now, "super_admin", SessionPolicy::default())
        .await
        .unwrap();
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_are_ended_by_their_owner_and_those_above() {
    let Some((t, auth, other)) = setup("auth_end_sessions").await else {
        return;
    };
    let (root, _, root_token, root_s) = fresh(&auth, "root", "super_admin").await;
    let (admin, _, _, admin_s) = fresh(&auth, "admin", "admin").await;
    let dev = user(&auth, "dev", "developer").await;
    let ed = user(&auth, "ed", "editor").await;
    let start = async |u: &User, agent: &str| {
        auth.start_session(
            u.id,
            Stage::Full,
            SignedBy::Email,
            Some("203.0.113.9"),
            agent,
        )
        .await
        .unwrap()
    };
    let (a, b, c) = (
        start(&ed, "one").await,
        start(&ed, "two").await,
        start(&ed, "three").await,
    );
    let mine = auth.session(&a).await.unwrap().unwrap();
    let list = auth.sessions_of(&ed, Some(&mine)).await.unwrap();
    let agents: Vec<_> = list.iter().map(|i| i.user_agent.as_str()).collect();
    assert_eq!(agents, ["three", "two", "one"]);
    assert!(list[2].current && !list[0].current && list[0].ip == "203.0.113.9");

    // Not someone else's, by its id.
    let theirs = auth.sessions_of(&root, None).await.unwrap()[0].id.clone();
    assert!(!auth.end_own_session(&mine, &theirs).await.unwrap());
    assert!(stage(&auth, &root_token).await.is_some());
    assert!(auth.end_own_session(&mine, &list[1].id).await.unwrap());
    assert!(stage(&other, &b).await.is_none() && stage(&other, &c).await.is_some());
    auth.end_other_sessions(&mine).await.unwrap();
    assert!(stage(&other, &c).await.is_none() && stage(&other, &a).await.is_some());

    // The users right for content accounts, a super-admin for the others.
    let end = async |s: &Session, u: &User| auth.end_sessions_of(s, u, None, &actor()).await;
    for u in [&root, &admin, &dev] {
        assert!(end(&admin_s, u).await.is_err());
    }
    // Deactivated, a privileged account is still one.
    let off = format!(
        "UPDATE engine_users SET active = false WHERE id = {}",
        dev.id
    );
    exec_sql(t.users(), &off).await.unwrap();
    assert!(end(&admin_s, &again(&auth, &dev).await).await.is_err());
    assert!(end(&mine, &ed).await.is_err());
    assert_eq!(end(&admin_s, &ed).await.unwrap(), 1);
    assert!(stage(&other, &a).await.is_none());
    assert_eq!(end(&root_s, &admin).await.unwrap(), 1);
    let rows = "SELECT count(*) FROM engine_audit WHERE action = 'end_sessions'";
    assert_eq!(query_i64(&t.db, rows).await.unwrap(), 2);
    t.cleanup().await;
}
