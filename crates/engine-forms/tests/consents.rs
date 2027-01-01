//! Consent records against PostgreSQL (skipped without
//! ENGINE_TEST_DATABASE_URL): the wording and the time of each answer,
//! withdrawals, what counts, and what keeps a record.

use std::sync::Arc;

use engine_db::testing::{TestDb, exec_sql, query_i64, query_text};
use engine_db::{Timestamp, migrate};
use engine_forms::consent::{self, Answer, State};
use engine_forms::spool::{Spool, Spooled, new_key};
use engine_forms::web::{BoxFuture, Hooks, Visitor, replay};
use engine_forms::{Consents, FormDef, FormStore, Forms, Submission, Who};
use engine_lifecycle::{Actor, ActorKind};
use serde_json::json;

const ADA: &str = "ada@example.org";

struct NoHooks;

impl Hooks for NoHooks {
    fn visitor<'a>(&'a self, _: &'a axum::http::HeaderMap) -> BoxFuture<'a, Option<Visitor>> {
        Box::pin(async { None })
    }
    fn page<'a>(
        &'a self,
        _: &'a str,
        _: &'a axum::http::HeaderMap,
        _: minijinja::Value,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }
    fn submitted<'a>(
        &'a self,
        _: &'a FormDef,
        _: &'a Submission,
        _: Option<&'a Visitor>,
        _: Option<&'a mut engine_db::Tx>,
    ) -> BoxFuture<'a, anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

fn newsletter(label: &str) -> FormDef {
    FormDef::parse_toml(
        "letter",
        &format!(
            "title = 'Letter'\nunique = 'email'\n[[fields]]\nname = 'email'\ntype = 'email'\n\
             [[fields]]\nname = 'ok'\ntype = 'checkbox'\nlabel = '{label}'\nconsent = 'letter'\n"
        ),
    )
    .unwrap()
}

async fn database(name: &str) -> Option<(TestDb, Consents)> {
    let t = TestDb::create(name).await?;
    migrate::apply(&t.db, &engine_forms::migrations())
        .await
        .unwrap();
    let c = Consents::new(t.db.clone());
    Some((t, c))
}

/// A post of `def` stored as the web handler does.
async fn post(t: &TestDb, def: &FormDef, email: &str, ok: bool, user: Option<i64>) -> Option<i64> {
    let data = json!({"email": email, "ok": ok});
    let key = new_key();
    let answers = consent::answers(def, &data, "en", user.map(|u| (u, "x@example.org")), &key);
    let unique = email.to_lowercase();
    FormStore::insert_keyed(
        &t.db,
        &key,
        &def.name,
        &data,
        Some(&unique),
        user,
        None,
        "ua",
        None,
        &answers,
    )
    .await
    .unwrap()
}

fn admin() -> Actor {
    Actor::new(ActorKind::Admin, Some("boss@example.org".into()))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_keeps_its_words_and_a_withdrawal_is_added() {
    let Some((t, c)) = database("consent_words_and_withdrawal").await else {
        return;
    };
    let first = newsletter("Send me the letter.");
    assert!(!c.given("letter", Who::Address(ADA)).await.unwrap());
    let sub = post(&t, &first, "Ada@Example.org", true, None).await;
    assert!(sub.is_some());
    assert!(c.given("letter", Who::Address(ADA)).await.unwrap());
    assert!(!c.given("other", Who::Address(ADA)).await.unwrap());
    assert!(
        !c.given("letter", Who::Address("bob@example.org"))
            .await
            .unwrap()
    );

    // Withdrawn by an administrator, once.
    let id = c.list(None, None, None, 10, 0).await.unwrap()[0].id;
    assert!(c.withdraw(id, &admin()).await.unwrap());
    assert!(!c.withdraw(id, &admin()).await.unwrap(), "nothing left");
    assert!(!c.given("letter", Who::Address(ADA)).await.unwrap());

    // The words change, and the same address signs up again: no second
    // submission, but a second answer, beside the untouched first.
    let second = newsletter("Send me the letter and offers.");
    assert_ne!(consent::digest(&first), consent::digest(&second));
    assert_eq!(post(&t, &second, ADA, true, None).await, None);
    assert!(c.given("letter", Who::Address(ADA)).await.unwrap());
    let now = c
        .list(Some("letter"), Some(State::Given), None, 10, 0)
        .await
        .unwrap();
    assert_eq!(now.len(), 1);
    let all = c.history(&now[0]).await.unwrap();
    let said: Vec<_> = all
        .iter()
        .map(|r| (r.state.as_str(), r.wording.as_deref()))
        .collect();
    assert_eq!(
        said,
        [
            ("given", Some("Send me the letter and offers.")),
            ("withdrawn", None),
            ("given", Some("Send me the letter.")),
        ]
    );
    assert_eq!(all[1].recorded_by.as_deref(), Some("boss@example.org"));
    assert!(all.iter().all(|r| r.submission_id == sub));
    assert_eq!(all[0].lang.as_deref(), Some("en"));
    assert_eq!(c.count(None, Some(State::Withdrawn)).await.unwrap(), 0);
    assert_eq!(c.purposes().await.unwrap(), ["letter"]);
    for sql in [
        "UPDATE engine_consents SET wording = 'x'",
        "UPDATE engine_consents SET state = 'given'",
    ] {
        assert!(exec_sql(&t.db, sql).await.is_err(), "{sql}");
    }
    // Not in the audit log: the address.
    let q = "SELECT count(*) FROM engine_audit WHERE action = 'consent.withdraw'";
    assert_eq!(query_i64(&t.db, q).await.unwrap(), 1);
    let q = "SELECT count(*) FROM engine_audit WHERE to_jsonb(engine_audit)::text LIKE '%ada@%'";
    assert_eq!(query_i64(&t.db, q).await.unwrap(), 0);

    // An empty box is an answer too, and the newest one holds.
    assert_eq!(post(&t, &second, ADA, false, None).await, None);
    assert!(!c.given("letter", Who::Address(ADA)).await.unwrap());
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_withdraws_their_own_and_not_an_addresss_owners() {
    let Some((t, c)) = database("consent_own").await else {
        return;
    };
    let def = newsletter("Send me the letter.");
    let me = Actor::new(ActorKind::App, Some(ADA.into()));
    // Account 7 typed Bob's address; then Bob answered himself.
    post(&t, &def, "bob@example.org", true, Some(7)).await;
    assert!(c.given("letter", Who::Account(7)).await.unwrap());
    assert_eq!(c.of_person(7, None).await.unwrap().len(), 1);
    post(&t, &def, "bob@example.org", true, None).await;
    assert!(c.of_person(7, None).await.unwrap().is_empty());
    assert!(!c.withdraw_own(7, None, "letter", &me).await.unwrap());
    assert!(
        c.given("letter", Who::Address("bob@example.org"))
            .await
            .unwrap()
    );

    // Their own address, given without the account.
    post(&t, &def, ADA, true, None).await;
    assert!(c.of_person(7, None).await.unwrap().is_empty());
    assert_eq!(c.of_person(7, Some(ADA)).await.unwrap().len(), 1);
    assert!(!c.withdraw_own(7, Some(ADA), "other", &me).await.unwrap());
    assert!(c.withdraw_own(7, Some(ADA), "letter", &me).await.unwrap());
    assert!(!c.given("letter", Who::Address(ADA)).await.unwrap());
    assert!(!c.given("letter", Who::Account(7)).await.unwrap());
    assert!(
        c.given("letter", Who::Address("bob@example.org"))
            .await
            .unwrap()
    );
    let q = "SELECT recorded_by FROM engine_consents WHERE state = 'withdrawn'";
    assert_eq!(query_text(&t.db, q).await.unwrap(), "self");
    t.cleanup().await;
}

/// A post from the spool keeps the time it was sent: a withdrawal made in
/// between holds, and a replay done twice records it once.
#[tokio::test(flavor = "multi_thread")]
async fn a_spooled_answer_keeps_the_time_it_was_sent() {
    let Some((t, c)) = database("consent_spooled").await else {
        return;
    };
    let site = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(site.path().join("forms")).unwrap();
    std::fs::write(
        site.path().join("forms/letter.toml"),
        "title = 'L'\n[[fields]]\nname = 'email'\ntype = 'email'\n\
         [[fields]]\nname = 'ok'\ntype = 'checkbox'\nlabel = 'New words'\nconsent = 'letter'\n",
    )
    .unwrap();
    let rt = tokio::runtime::Handle::current();
    let forms = Forms::open(site.path(), Some(t.db.clone()), rt)
        .await
        .unwrap();
    let spool = Arc::new(Spool::open(&site.path().join("spool"), 1 << 20).unwrap());
    forms.set_spool(spool.clone());

    let sent = Timestamp::now().minus_minutes(60);
    let answer = Answer {
        purpose: "letter".into(),
        given: true,
        wording: "Old words".into(),
        lang: "pl".into(),
        subject: ADA.into(),
        at: sent,
    };
    let spooled = Spooled {
        key: new_key(),
        form: "letter".into(),
        data: json!({"email": ADA, "ok": true}),
        unique: None,
        user_id: None,
        visitor_name: None,
        visitor_email: None,
        ip: None,
        user_agent: "ua".into(),
        created_at: "2026-01-01 00:00 UTC".into(),
        store: true,
        consents: vec![answer],
    };
    // Given and withdrawn while the post waited.
    let def = newsletter("Send me the letter.");
    post(&t, &def, ADA, true, None).await;
    let id = c.list(None, None, None, 1, 0).await.unwrap()[0].id;
    assert!(c.withdraw(id, &admin()).await.unwrap());
    for _ in 0..2 {
        spool.push(&spooled, "client").unwrap();
        assert_eq!(replay(&forms, &NoHooks).await.unwrap(), 1);
    }
    let now = c.list(None, None, None, 10, 0).await.unwrap();
    assert_eq!((now.len(), now[0].state.as_str()), (1, "withdrawn"));
    let all = c.history(&now[0]).await.unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[2].wording.as_deref(), Some("Old words"));
    assert_eq!(all[2].lang.as_deref(), Some("pl"));
    assert_eq!(all[2].at(), sent.iso());
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn moderation_holds_and_the_undo() {
    let Some((t, c)) = database("consent_moderation").await else {
        return;
    };
    let def = newsletter("Send me the letter.");
    let id = post(&t, &def, ADA, true, None).await.unwrap();
    let status =
        |s: &str| format!("UPDATE engine_form_submissions SET status = '{s}' WHERE id = {id}");
    // Waiting for a moderator, then rejected and deleted: never counts.
    exec_sql(&t.db, &status("held")).await.unwrap();
    assert!(!c.given("letter", Who::Address(ADA)).await.unwrap());
    assert_eq!(c.count(None, None).await.unwrap(), 0);
    exec_sql(&t.db, &status("published")).await.unwrap();
    assert!(c.given("letter", Who::Address(ADA)).await.unwrap());
    exec_sql(&t.db, &status("rejected")).await.unwrap();
    let store = FormStore::new(t.db.clone());
    assert!(store.delete_submission(id).await.unwrap());
    assert!(!c.given("letter", Who::Address(ADA)).await.unwrap());
    let all = "SELECT count(*) FROM engine_consents";
    assert_eq!(query_i64(&t.db, all).await.unwrap(), 0);

    // A published one's answer outlives it; a hold on the form keeps it.
    let id = post(&t, &def, ADA, true, None).await.unwrap();
    assert!(store.delete_submission(id).await.unwrap());
    assert!(c.given("letter", Who::Address(ADA)).await.unwrap());
    exec_sql(
        &t.db,
        "INSERT INTO engine_legal_holds (name, reason, kind, target_type, set_by)
         VALUES ('case', 'court', 'form', 'letter', 'boss')",
    )
    .await
    .unwrap();
    assert!(
        exec_sql(&t.db, "DELETE FROM engine_consents")
            .await
            .is_err()
    );
    exec_sql(
        &t.db,
        "UPDATE engine_legal_holds SET lifted_at = now(), lifted_by = 'boss'",
    )
    .await
    .unwrap();

    // A form made in the admin: the purpose is beside the definition,
    // which an older version can read.
    store.create_form("letter", &def.to_json()).await.unwrap();
    let kept = store
        .admin_form("letter")
        .await
        .unwrap()
        .unwrap()
        .definition;
    assert_eq!(FormDef::from_json("letter", &kept).unwrap(), def);
    let q = "SELECT definition::text FROM engine_forms";
    assert!(!query_text(&t.db, q).await.unwrap().contains("consent"));

    let all = engine_forms::migrations();
    migrate::rollback(&t.db, &all, Some("forms/0005_retention"))
        .await
        .unwrap();
    assert!(
        exec_sql(&t.db, "SELECT 1 FROM engine_consents")
            .await
            .is_err()
    );
    exec_sql(&t.db, "DELETE FROM engine_form_submissions")
        .await
        .unwrap();
    migrate::apply(&t.db, &all).await.unwrap();
    t.cleanup().await;
}
