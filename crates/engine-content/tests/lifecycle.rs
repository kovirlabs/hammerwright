//! The model lifecycle through the content store: type-file rules,
//! cross-field checks, `unique`, the app's validators and before/after
//! hooks, sinks, the audit log and restore. Against the test database
//! (ENGINE_TEST_DATABASE_URL; skipped when unset).

use std::path::Path;
use std::sync::{Arc, Mutex};

use engine_content::Registry;
use engine_content::lifecycle::{self, Action, Actor, ActorKind, HookError, Lifecycle};
use engine_content::schema::{self, SyncOptions};
use engine_content::store::{Changes, SaveError, Status, Store};
use engine_db::migrate;
use engine_db::testing::TestDb;
use serde_json::json;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

const EVENT: &str = r#"
[[fields]]
name = "title"
type = "text"
required = true
min_length = 3
max_length = 80
[[fields]]
name = "code"
type = "text"
pattern = "[A-Z]{2}[0-9]{2}"
pattern_message = "must be two capitals and two digits, like AB12"
unique = true
[[fields]]
name = "format"
type = "text"
one_of = ["talk", "workshop"]
[[fields]]
name = "venue"
type = "text"
[[fields]]
name = "starts_on"
type = "date"
[[fields]]
name = "ends_on"
type = "date"
[[fields]]
name = "door_code"
type = "text"
sensitive = true
[[checks]]
field = "ends_on"
after = "starts_on"
[[checks]]
field = "venue"
required_when = { field = "format", equals = "workshop" }
"#;

async fn setup(t: &TestDb, life: Lifecycle) -> (tempfile::TempDir, Store) {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "site.toml", "[site]\nname='T'\n");
    write(d.path(), "types/event.toml", EVENT);
    let reg = Registry::load(d.path()).unwrap();
    schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
    let sql = std::fs::read_dir(migrate::site_dir(d.path()))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect::<String>();
    assert!(
        sql.contains("CREATE UNIQUE INDEX IF NOT EXISTS content_event_code_unique"),
        "{sql}"
    );
    let mut all = engine_content::migrations();
    all.extend(migrate::site_migrations(d.path()).unwrap());
    migrate::apply(&t.db, &all).await.unwrap();
    assert!(lifecycle::attach(&t.db, life));
    (d, Store::new(t.db.clone(), Arc::new(reg)))
}

fn errors(e: SaveError) -> Vec<(String, String)> {
    match e {
        SaveError::Invalid(v) => v.0,
        other => panic!("expected field errors, got {other}"),
    }
}

fn admin() -> Actor {
    Actor::admin("ed@example.org", "req-1".into())
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_checks_hooks_audit_and_restore() {
    let Some(t) = TestDb::create("content_lifecycle").await else {
        return;
    };
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut life = Lifecycle::new();
    life.validate(
        "event",
        Arc::new(|r, e| {
            if r.text("title").is_some_and(|t| t.contains("TODO")) {
                e.push("title", "still says TODO");
            }
        }),
    );
    // Trims the title, refuses a cancelled one, and reads in the save's
    // transaction.
    life.before(
        "event",
        Action::SAVES,
        Arc::new(|mut ch| {
            Box::pin(async move {
                if let Some(t) = ch.text("title").map(|t| t.trim().to_string()) {
                    ch.set("title", t);
                }
                if ch.text("title") == Some("cancelled") {
                    return Err(ch.reject("title", "cannot be cancelled"));
                }
                let n: i64 = engine_db::query("SELECT count(*) FROM content_event")
                    .scalar(&mut *ch.tx())
                    .await?;
                if ch.action == Action::Create && n >= 10 {
                    return Err(ch.reject("_", "ten events are enough"));
                }
                Ok(ch)
            })
        }),
    );
    life.before(
        "event",
        &[Action::Delete],
        Arc::new(|ch| {
            Box::pin(async move {
                if ch.get("format") == Some(&json!("workshop")) {
                    return Err(HookError::Invalid({
                        let mut e = lifecycle::FieldErrors::default();
                        e.push("_", "workshops are never deleted");
                        e
                    }));
                }
                Ok(ch)
            })
        }),
    );
    let s = seen.clone();
    life.after(
        "*",
        Action::ALL,
        Arc::new(move |_db, ev| {
            let s = s.clone();
            Box::pin(async move {
                s.lock().unwrap().push(ev.name());
                Ok(())
            })
        }),
    );
    let sunk: Arc<Mutex<Vec<String>>> = Arc::default();
    let k = sunk.clone();
    life.sink(Arc::new(move |_tx, ev| {
        k.lock()
            .unwrap()
            .push(format!("{} {}", ev.name(), ev.actor.kind.as_str()));
        Box::pin(async { Ok(()) })
    }));
    let (_d, store) = setup(&t, life).await;

    // Field rules, with the shared messages.
    let bad = Changes::default()
        .set("title", "Hi")
        .set("code", "ab1")
        .set("format", "party");
    let e = errors(store.create("event", &bad, &admin()).await.unwrap_err());
    assert!(
        e.contains(&("title".into(), "is shorter than 3 characters".into())),
        "{e:?}"
    );
    assert!(
        e.contains(&(
            "code".into(),
            "must be two capitals and two digits, like AB12".into()
        )),
        "{e:?}"
    );
    assert!(
        e.contains(&("format".into(), "must be one of: talk, workshop".into())),
        "{e:?}"
    );

    // Cross-field checks and the app's validator.
    let e = errors(
        store
            .create(
                "event",
                &Changes::default()
                    .set("title", "TODO later")
                    .set("format", "workshop")
                    .set("starts_on", "2026-05-02")
                    .set("ends_on", "2026-05-01"),
                &admin(),
            )
            .await
            .unwrap_err(),
    );
    assert!(
        e.contains(&("ends_on".into(), "must be after `starts_on`".into())),
        "{e:?}"
    );
    assert!(
        e.contains(&(
            "venue".into(),
            "is required when `format` is workshop".into()
        )),
        "{e:?}"
    );
    assert!(
        e.contains(&("title".into(), "still says TODO".into())),
        "{e:?}"
    );

    // A before hook changes a value (checked again) or refuses the save.
    let ev = store
        .create(
            "event",
            &Changes::default()
                .set("title", "  Rust night  ")
                .set("code", "RN26")
                .set("format", "workshop")
                .set("venue", "Hall")
                .set("door_code", "4711")
                .status(Status::Published),
            &admin(),
        )
        .await
        .unwrap();
    assert_eq!(ev.fields["title"], "Rust night");
    let e = errors(
        store
            .create(
                "event",
                &Changes::default().set("title", "cancelled"),
                &admin(),
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(
        e,
        [("title".to_string(), "cannot be cancelled".to_string())]
    );

    // `unique`: checked in the save, and backed by the index.
    let e = errors(
        store
            .create(
                "event",
                &Changes::default()
                    .set("title", "Another")
                    .set("code", "RN26"),
                &admin(),
            )
            .await
            .unwrap_err(),
    );
    assert_eq!(
        e,
        [(
            "code".to_string(),
            "is already used by another event".to_string()
        )]
    );

    // Updates: a status change is a publish or unpublish.
    let api = Actor::api("bot@example.org (API token ab…)".into(), "req-2".into());
    let ev = store
        .update(
            "event",
            ev.id,
            ev.version,
            &Changes::default()
                .set("title", "Rust evening")
                .set("door_code", "0000"),
            &api,
        )
        .await
        .unwrap();
    let ev = store
        .update(
            "event",
            ev.id,
            ev.version,
            &Changes::default().status(Status::Draft),
            &api,
        )
        .await
        .unwrap();
    // A refused delete changes nothing.
    let e = errors(
        store
            .delete("event", ev.id, Some(ev.version), &admin())
            .await
            .unwrap_err(),
    );
    assert_eq!(
        e,
        [("_".to_string(), "workshops are never deleted".to_string())]
    );

    // Restore: version 1's fields as a new version, noted in the log.
    let restored = store
        .restore(
            "event",
            ev.id,
            1,
            ev.version,
            |_| true,
            None,
            &Actor::console(),
        )
        .await
        .unwrap();
    let restored = restored.into_item();
    assert_eq!(restored.fields["title"], "Rust night");
    assert_eq!(restored.version, ev.version + 1);
    assert_eq!(restored.status, Status::Draft, "status stays as it is");
    let conflict = store
        .restore(
            "event",
            ev.id,
            1,
            ev.version,
            |_| true,
            None,
            &Actor::console(),
        )
        .await
        .unwrap_err();
    assert!(matches!(conflict, SaveError::Conflict { .. }), "{conflict}");

    // The audit log: one row per save, in order, with who and what.
    let (rows, total) = lifecycle::audit::list(&t.db, &Default::default(), 50, 0)
        .await
        .unwrap();
    assert_eq!(total, 4, "{rows:#?}");
    let actions: Vec<&str> = rows.iter().rev().map(|r| r.action.as_str()).collect();
    assert_eq!(actions, ["create", "update", "unpublish", "update"]);
    let create = &rows[3];
    assert_eq!(create.actor_kind, "admin");
    assert_eq!(create.actor.as_deref(), Some("ed@example.org"));
    assert_eq!(create.request_id.as_deref(), Some("req-1"));
    assert_eq!(create.changes["title"], json!({ "to": "Rust night" }));
    assert_eq!(create.changes["door_code"], json!({ "to": "[redacted]" }));
    let update = &rows[2];
    assert_eq!(update.actor_kind, "api");
    assert_eq!(
        update.changes,
        json!({
            "title": { "from": "Rust night", "to": "Rust evening" },
            "door_code": { "from": "[redacted]", "to": "[redacted]" },
        })
    );
    assert_eq!(
        rows[1].changes,
        json!({ "status": { "from": "published", "to": "draft" } })
    );
    assert_eq!(rows[0].note.as_deref(), Some("restored version 1"));
    assert_eq!(rows[0].actor_kind, ActorKind::Console.as_str());
    // Filters.
    let f = lifecycle::audit::Filter {
        actor: Some("BOT@".into()),
        ..Default::default()
    };
    let (rows, n) = lifecycle::audit::list(&t.db, &f, 50, 0).await.unwrap();
    assert_eq!(n, 2);
    assert!(rows.iter().all(|r| r.actor_kind == "api"));
    let f = lifecycle::audit::Filter {
        since: Some("not a day".into()),
        ..Default::default()
    };
    assert!(lifecycle::audit::list(&t.db, &f, 50, 0).await.is_err());

    // Append-only: the table refuses changes outside the prune.
    let err = engine_db::query("UPDATE engine_audit SET actor = 'x'")
        .execute(&t.db)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("append-only"), "{err}");
    assert!(
        engine_db::query("DELETE FROM engine_audit")
            .execute(&t.db)
            .await
            .is_err()
    );
    let cfg = lifecycle::audit::AuditConfig {
        retention_days: 1,
        ..Default::default()
    };
    assert_eq!(
        lifecycle::audit::prune(&t.db, &cfg).await.unwrap().removed,
        0
    );

    // After hooks ran after each commit; sinks saw each event (in its
    // transaction), refused saves reached neither.
    let names = seen.lock().unwrap().clone();
    assert_eq!(
        names,
        [
            "content.event.create",
            "content.event.update",
            "content.event.unpublish",
            "content.event.update"
        ]
    );
    let sunk = sunk.lock().unwrap().clone();
    assert_eq!(sunk[0], "content.event.create admin");
    assert_eq!(sunk.len(), 4);
    t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_sink_rolls_the_save_back() {
    let Some(t) = TestDb::create("content_lifecycle_sink").await else {
        return;
    };
    let mut life = Lifecycle::new();
    life.sink(Arc::new(|_tx, _ev| {
        Box::pin(async { Err(anyhow::anyhow!("the queue is gone")) })
    }));
    let (_d, store) = setup(&t, life).await;
    let e = store
        .create("event", &Changes::default().set("title", "Lost"), &admin())
        .await
        .unwrap_err();
    assert!(e.to_string().contains("the queue is gone"), "{e}");
    let n: i64 = engine_db::query("SELECT count(*) FROM content_event")
        .scalar(&t.db)
        .await
        .unwrap();
    let a: i64 = engine_db::query("SELECT count(*) FROM engine_audit")
        .scalar(&t.db)
        .await
        .unwrap();
    assert_eq!((n, a), (0, 0));
    t.cleanup().await;
}
