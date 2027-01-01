//! Retention rules, the cleanup and legal holds on forms against
//! PostgreSQL (skipped without ENGINE_TEST_DATABASE_URL).

use std::collections::BTreeMap;
use std::time::Duration;

use engine_db::testing::TestDb;
use engine_db::{Db, migrate, query};
use engine_forms::retention::{Due, RuleError};
use engine_forms::{FormDef, FormStore, SaveError};
use engine_lifecycle::Actor;
use engine_lifecycle::holds::{self, HoldError, Target};
use serde_json::json;

const LONG: Duration = Duration::from_secs(600);

async fn store(t: &TestDb) -> FormStore {
    migrate::apply(&t.db, &engine_forms::migrations())
        .await
        .unwrap();
    FormStore::new(t.db.clone())
}

/// `n` submissions of `form`, `age` days old.
async fn fill(db: &Db, form: &str, n: i64, age: i64) {
    query(
        "INSERT INTO engine_form_submissions (form, data, created_at)
         SELECT $1, '{\"email\": \"kim@example.org\"}', now() - make_interval(days => $3::int)
         FROM generate_series(1, $2)",
    )
    .bind(form)
    .bind(n)
    .bind(age)
    .execute(db)
    .await
    .unwrap();
}

async fn n(db: &Db, sql: &str) -> i64 {
    query(sql).scalar(db).await.unwrap()
}

async fn hold(db: &Db, target: Target, name: &str) -> i64 {
    let mut tx = db.begin().await.unwrap();
    let h = holds::set(&mut tx, &target, name, "a claim", &Actor::cli(None))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    h.id
}

fn file(name: &str, days: Option<u32>) -> (String, FormDef) {
    let days = days.map_or(String::new(), |d| format!("retention_days = {d}\n"));
    let text = format!("title = 'T'\n{days}[[fields]]\nname = 'email'\n");
    (name.into(), FormDef::parse_toml(name, &text).unwrap())
}

fn held<T: std::fmt::Debug>(r: Result<T, SaveError>) -> bool {
    matches!(r, Err(SaveError::Held(_)))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_is_confirmed_and_the_cleanup_counts_what_it_deletes() {
    let Some(t) = TestDb::create("forms_retention_rule").await else {
        return;
    };
    let s = store(&t).await;
    let who = Actor::cli(Some("kim".into()));
    let none = BTreeMap::new();
    fill(&t.db, "contact", 1203, 40).await;
    fill(&t.db, "contact", 2, 10).await;
    fill(&t.db, "other", 3, 4000).await;
    // No rule: nothing goes.
    assert!(s.expire(&none, &who, LONG).await.unwrap().is_empty());
    // Turning it on asks, with the number; more than was shown asks again.
    let set = |days, ok| s.set_rule("contact", days, "admin", ok, &who);
    for ok in [None, Some(1202)] {
        assert!(matches!(
            set(Some(30), ok).await,
            Err(RuleError::Confirm { would_go: 1203 })
        ));
    }
    assert!(matches!(set(Some(0), None).await, Err(RuleError::Days)));
    set(Some(30), Some(1203)).await.unwrap();
    // Longer needs no question, shorter does.
    set(Some(35), None).await.unwrap();
    assert!(matches!(
        set(Some(5), None).await,
        Err(RuleError::Confirm { would_go: 1205 })
    ));
    // Two nodes at once: each submission is counted once.
    let (a, b) = tokio::join!(s.expire(&none, &who, LONG), s.expire(&none, &who, LONG));
    let removed: i64 = a
        .unwrap()
        .iter()
        .chain(&b.unwrap())
        .map(|e| e.removed)
        .sum();
    assert_eq!(removed, 1203);
    assert_eq!(
        n(&t.db, "SELECT count(*) FROM engine_form_submissions").await,
        5
    );
    let audited = "SELECT coalesce(sum((changes #>> '{submissions,from}')::bigint), 0)::bigint
        FROM engine_audit WHERE object_type = 'form_submissions' AND object_id = 'contact'";
    assert_eq!(n(&t.db, audited).await, 1203);
    assert_eq!(
        n(
            &t.db,
            "SELECT count(*) FROM engine_audit WHERE engine_audit::text LIKE '%example.org%'"
        )
        .await,
        0,
        "no personal data"
    );
    // A run that died between two batches: its count is not lost, neither
    // to the next run nor to the end of the rule.
    query("UPDATE engine_form_retention SET removed = 7")
        .execute(&t.db)
        .await
        .unwrap();
    let e = s.expire(&none, &who, LONG).await.unwrap();
    assert_eq!((e.len(), e[0].removed), (1, 7));
    query("UPDATE engine_form_retention SET removed = 4")
        .execute(&t.db)
        .await
        .unwrap();
    set(None, None).await.unwrap();
    assert_eq!(n(&t.db, audited).await, 1214);
    // Out of time: one batch, and the count of it.
    fill(&t.db, "contact", 700, 40).await;
    set(Some(30), Some(700)).await.unwrap();
    let e = s.expire(&none, &who, Duration::ZERO).await.unwrap();
    assert_eq!(e[0].removed, 500);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_form_files_rule_waits_until_it_is_confirmed() {
    let Some(t) = TestDb::create("forms_retention_file").await else {
        return;
    };
    let s = store(&t).await;
    let who = Actor::cli(None);
    fill(&t.db, "news", 4, 50).await;
    let days = |d| BTreeMap::from([file("news", d)]);
    let at = async |f: &BTreeMap<String, FormDef>| {
        let r = s.retention("news", f.get("news")).await.unwrap();
        (r.rule.map(|r| r.days), r.waiting, r.now.due, r.then.due)
    };
    let f = days(Some(30));
    assert!(s.expire(&f, &who, LONG).await.unwrap().is_empty());
    assert_eq!(at(&f).await, (None, Some(30), 0, 4));
    s.set_rule("news", Some(30), "file", Some(4), &who)
        .await
        .unwrap();
    assert_eq!(at(&f).await, (Some(30), None, 4, 0));
    // The file asks for longer: followed before anything is deleted.
    let f = days(Some(90));
    assert!(s.expire(&f, &who, LONG).await.unwrap().is_empty());
    assert_eq!(at(&f).await.0, Some(90));
    // Shorter waits again; no wish at all ends the rule.
    let f = days(Some(40));
    assert!(s.expire(&f, &who, LONG).await.unwrap().is_empty());
    assert_eq!(at(&f).await, (Some(90), Some(40), 0, 4));
    s.expire(&days(None), &who, LONG).await.unwrap();
    assert_eq!(at(&days(None)).await.0, None);
    // Not in the definition of a form made in the admin: older nodes read it.
    assert!(FormDef::from_json("news", &f["news"].to_json()).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_form_or_submission_is_deleted_by_nothing() {
    let Some(t) = TestDb::create("forms_legal_hold").await else {
        return;
    };
    let s = store(&t).await;
    let db = &t.db;
    let who = Actor::cli(None);
    let none = BTreeMap::new();
    let def = file("survey", None).1.to_json();
    s.create_form("survey", &def).await.unwrap();
    fill(db, "survey", 3, 100).await;
    let id = n(db, "SELECT min(id) FROM engine_form_submissions").await;
    let one = hold(db, Target::Submission("survey".into(), id), "Case 1").await;
    // The same name once per target; a hold is never deleted.
    let mut tx = db.begin().await.unwrap();
    let again = Target::Submission("survey".into(), id);
    assert!(matches!(
        holds::set(&mut tx, &again, " case 1", "x", &who).await,
        Err(HoldError::Exists)
    ));
    drop(tx);
    assert!(
        query("DELETE FROM engine_legal_holds")
            .execute(db)
            .await
            .is_err()
    );

    // Every delete path of the forms: the admin's two buttons, a bundle
    // import's and any other SQL, the cleanup.
    let paths = async || {
        assert!(held(s.delete_submission(id).await));
        assert!(held(s.delete_form("survey", 1).await));
        for sql in [
            "DELETE FROM engine_forms WHERE name = 'survey'",
            "UPDATE engine_forms SET name = 'gone'",
            "DELETE FROM engine_form_submissions",
            "UPDATE engine_form_submissions SET data = '{}'",
            "UPDATE engine_form_submissions SET deleted = true",
            "TRUNCATE engine_form_submissions CASCADE",
            "TRUNCATE engine_forms",
        ] {
            let e = query(sql).execute(db).await.unwrap_err();
            assert!(holds::refusal(&e).is_some(), "{sql}: {e}");
        }
    };
    paths().await;
    s.set_rule("survey", Some(30), "admin", Some(2), &who)
        .await
        .unwrap();
    assert_eq!(s.due("survey", 30).await.unwrap(), Due { due: 2, held: 1 });
    assert_eq!(s.expire(&none, &who, LONG).await.unwrap()[0].removed, 2);
    assert!(s.submission(id).await.unwrap().is_some());

    // The form's own hold keeps all of them, and those to come.
    let all = hold(db, Target::Form("survey".into()), "Case 2").await;
    holds::lift(db, one, &who).await.unwrap().unwrap();
    assert!(holds::lift(db, one, &who).await.unwrap().is_none());
    fill(db, "survey", 2, 100).await;
    paths().await;
    assert!(s.expire(&none, &who, LONG).await.unwrap().is_empty());
    assert_eq!(s.due("survey", 30).await.unwrap(), Due { due: 0, held: 3 });
    // Editing the form still works, and so does moderation.
    s.update_form("survey", 1, &def).await.unwrap();
    query("UPDATE engine_form_submissions SET status = 'held'")
        .execute(db)
        .await
        .unwrap();
    assert!(s.decide(id, false, None).await.unwrap().is_some());

    holds::lift(db, all, &who).await.unwrap().unwrap();
    assert_eq!(s.expire(&none, &who, LONG).await.unwrap()[0].removed, 3);
    s.delete_form("survey", 2).await.unwrap();
    let audited = "SELECT count(*) FROM engine_audit WHERE object_type = 'legal_hold'";
    assert_eq!(n(db, audited).await, 4);
}

/// A delete that is under way when a hold is set ends first; one that
/// starts after it sees the hold, also while its transaction is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_hold_and_a_delete_do_not_cross() {
    let Some(t) = TestDb::create("forms_hold_race").await else {
        return;
    };
    let s = store(&t).await;
    fill(&t.db, "f", 1, 0).await;
    let id = n(&t.db, "SELECT id FROM engine_form_submissions").await;
    let mut tx = t.db.begin().await.unwrap();
    let who = Actor::cli(None);
    holds::set(&mut tx, &Target::Form("f".into()), "c", "r", &who)
        .await
        .unwrap();
    let del = tokio::spawn({
        let s = s.clone();
        async move { s.delete_submission(id).await }
    });
    // Until the delete waits for the hold's lock.
    let waits = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
        AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
    while n(&t.db, waits).await == 0 {
        assert!(!del.is_finished(), "the delete did not wait");
        tokio::task::yield_now().await;
    }
    tx.commit().await.unwrap();
    assert!(held(del.await.unwrap()));
}

#[cfg(feature = "media")]
#[tokio::test(flavor = "multi_thread")]
async fn files_go_with_their_submission_unless_something_uses_them() {
    use engine_media::{MediaConfig, MediaError, MediaStore, Upload};
    let Some(t) = TestDb::create("forms_retention_files").await else {
        return;
    };
    let mut all = engine_forms::migrations();
    all.extend(engine_media::migrations());
    migrate::apply(&t.db, &all).await.unwrap();
    let db = &t.db;
    let s = FormStore::new(db.clone());
    let dir = tempfile::tempdir().unwrap();
    let media = MediaStore::new(
        db.clone(),
        MediaConfig::from_site(None).unwrap(),
        dir.path().to_path_buf(),
    );
    let mut ids = Vec::new();
    for i in 0..4 {
        let pdf = format!("%PDF-1.4\n% {i}\n%%EOF\n");
        let m = media
            .upload(Upload {
                bytes: pdf.as_bytes(),
                filename: "cv.pdf",
                alt: "",
                private: true,
                uploaded_by: None,
                upload_id: None,
            })
            .await
            .unwrap();
        ids.push(m.id);
    }
    // One submission's own file, one shared by two submissions, one an
    // app's table refers to, one of a held submission.
    let mut subs = Vec::new();
    for i in [0, 1, 1, 2, 3] {
        let data = json!({"cv": {"media_id": ids[i], "name": "cv.pdf"}, "name": "Kim"});
        subs.push(
            s.insert("jobs", &data, None, None, None, "")
                .await
                .unwrap()
                .unwrap(),
        );
    }
    query("CREATE TABLE app_cv (media_id bigint REFERENCES engine_media (id))")
        .execute(db)
        .await
        .unwrap();
    query("INSERT INTO app_cv VALUES ($1)")
        .bind(ids[2])
        .execute(db)
        .await
        .unwrap();
    let h = hold(db, Target::Submission("jobs".into(), subs[4]), "Case").await;
    assert!(matches!(
        media.delete(ids[3], 1).await,
        Err(MediaError::Held(_))
    ));
    assert_eq!(s.sweep_files(&media).await.unwrap(), 0);
    for i in [0, 1, 3] {
        assert!(s.delete_submission(subs[i]).await.unwrap());
    }
    assert_eq!(s.sweep_files(&media).await.unwrap(), 1);
    let left = async || {
        let mut v = Vec::new();
        for id in &ids {
            v.push(media.get(*id).await.unwrap().is_some());
        }
        v
    };
    assert_eq!(left().await, [false, true, true, true]);
    // The last submission with the shared file, and the lifted hold's.
    holds::lift(db, h, &Actor::cli(None)).await.unwrap();
    s.delete_submission(subs[2]).await.unwrap();
    s.delete_submission(subs[4]).await.unwrap();
    assert_eq!(s.sweep_files(&media).await.unwrap(), 2);
    assert_eq!(left().await, [false, false, true, false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_migration_goes_down_unless_a_hold_stands() {
    let Some(t) = TestDb::create("forms_retention_down").await else {
        return;
    };
    let s = store(&t).await;
    let all = engine_forms::migrations();
    fill(&t.db, "f", 1, 0).await;
    let h = hold(&t.db, Target::Form("f".into()), "c").await;
    assert!(
        migrate::rollback_with(&t.db, &all, Some("forms/0004_records"), true)
            .await
            .is_err()
    );
    holds::lift(&t.db, h, &Actor::cli(None)).await.unwrap();
    let undone = migrate::rollback_with(&t.db, &all, Some("forms/0004_records"), true)
        .await
        .unwrap();
    assert_eq!(undone, ["forms/0006_consents", "forms/0005_retention"]);
    s.delete_submission(1).await.unwrap();
    let again = migrate::apply(&t.db, &all).await.unwrap();
    assert!(again.iter().rev().eq(undone.iter()), "{again:?}");
}
