//! The archive and the retention rules of content, at the store: against
//! the test database (ENGINE_TEST_DATABASE_URL; skipped when unset). Over
//! HTTP and through the job queue: `crates/engine-cli/tests/archive.rs`.

use std::sync::Arc;
use std::time::Duration;

use engine_content::Registry;
use engine_content::lifecycle::holds::{self, Target};
use engine_content::retention::{Due, RuleError};
use engine_content::schema::{self, SyncOptions};
use engine_content::store::{
    Actor, Archived, Changes, Item, Key, ListQuery, SaveError, Status, Store,
};
use engine_db::testing::TestDb;
use engine_db::{Db, migrate, query};

struct Site {
    t: TestDb,
    store: Store,
    who: Actor,
    _dir: tempfile::TempDir,
}

impl Site {
    /// Types `note` and the singleton `about`, applied by `migrations`.
    async fn new(name: &str) -> Option<Site> {
        let t = TestDb::create(name).await?;
        let d = tempfile::tempdir().unwrap();
        let field = "[[fields]]\nname = 'title'\ntype = 'text'\nrequired = true\n";
        std::fs::create_dir_all(d.path().join("types")).unwrap();
        std::fs::write(d.path().join("site.toml"), "[site]\nname='T'\n").unwrap();
        std::fs::write(d.path().join("types/note.toml"), field).unwrap();
        let single = format!("singleton = true\n{field}");
        std::fs::write(d.path().join("types/about.toml"), single).unwrap();
        let reg = Registry::load(d.path()).unwrap();
        schema::sync(d.path(), &reg, SyncOptions::default()).unwrap();
        let mut all = engine_content::migrations();
        all.extend(migrate::site_migrations(d.path()).unwrap());
        migrate::apply(&t.db, &all).await.unwrap();
        Some(Site {
            store: Store::new(t.db.clone(), Arc::new(reg)),
            t,
            who: Actor::cli(Some("kim".into())),
            _dir: d,
        })
    }

    fn db(&self) -> &Db {
        &self.t.db
    }

    async fn note(&self, title: &str, status: Status) -> Item {
        let ch = Changes::default().set("title", title).status(status);
        self.store.create("note", &ch, &self.who).await.unwrap()
    }

    async fn get(&self, id: i64) -> Item {
        let i = self.store.get("note", &Key::Id(id), None).await.unwrap();
        i.expect("the note is there")
    }

    async fn listed(&self, archived: Archived) -> Vec<i64> {
        let q = ListQuery {
            status: None,
            order: "oldest".into(),
            archived,
            ..Default::default()
        };
        let all = self.store.list("note", &q).await.unwrap();
        assert_eq!(
            self.store.count("note", &q).await.unwrap(),
            all.len() as i64
        );
        all.iter().map(|i| i.id).collect()
    }

    async fn n(&self, sql: &str) -> i64 {
        query(sql).scalar(self.db()).await.unwrap()
    }

    async fn exec(&self, sql: &str) {
        query(sql).execute(self.db()).await.unwrap();
    }
}

fn refused<T: std::fmt::Debug>(r: Result<T, SaveError>, why: &str) {
    match r {
        Err(SaveError::Invalid(e)) => assert!(e.to_string().contains(why), "{e}"),
        other => panic!("not refused with `{why}`: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_archived_item_is_a_draft_nothing_changes_until_it_is_restored() {
    let Some(s) = Site::new("content_archive").await else {
        return;
    };
    let (st, who) = (&s.store, &s.who);
    let live = s.note("Live", Status::Published).await;
    let other = s.note("Other", Status::Draft).await;
    let title = |t: &str| Changes::default().set("title", t);

    // Over a published item with a staged draft: that draft is the item's,
    // and the version that was live is in the history.
    let staged = st
        .save("note", live.id, live.version, &title("Next"), who)
        .await
        .unwrap();
    let r = st.archive("note", live.id, live.version, who).await;
    assert!(matches!(r, Err(SaveError::Conflict { .. })), "{r:?}");
    let v = staged.item().version;
    let gone = st.archive("note", live.id, v, who).await.unwrap();
    assert_eq!(gone.status, Status::Draft);
    assert_eq!(gone.fields["title"], "Next");
    let revs = st.revisions("note", live.id).await.unwrap();
    assert!(revs.iter().any(|r| r.data["fields"]["title"] == "Live"));
    let marks = st.archived("note", &[live.id, other.id]).await.unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[&live.id].by.as_deref(), Some("kim (cli)"));
    assert_eq!(
        s.n(
            "SELECT count(*) FROM engine_audit WHERE action = 'unpublish' AND note LIKE 'archived%'"
        )
        .await,
        1
    );

    // Lists leave it out unless asked.
    assert_eq!(s.listed(Archived::No).await, [other.id]);
    assert_eq!(s.listed(Archived::Only).await, [live.id]);
    assert_eq!(s.listed(Archived::Any).await, [live.id, other.id]);

    // Every way to change it, SQL as an older binary writes it included.
    let publish = Changes::default().status(Status::Published);
    let why = "in the archive";
    let v = gone.version;
    refused(st.save("note", live.id, v, &title("X"), who).await, why);
    refused(st.update("note", live.id, v, &publish, who).await, why);
    refused(st.archive("note", live.id, v, who).await, why);
    let r = st.restore("note", live.id, 1, v, |_| true, None, who).await;
    refused(r, why);
    for sql in [
        "UPDATE content_note SET status = 'published' WHERE id = 1",
        "UPDATE content_note SET title = 'Y', version = version + 1 WHERE id = 1",
        "INSERT INTO engine_staged_drafts (item_type, item_id, base_version, slug, fields)
         VALUES ('note', 1, 1, 'x', '{}')",
    ] {
        let e = query(sql).execute(s.db()).await.unwrap_err();
        assert!(e.to_string().contains(why), "{sql}: {e}");
    }
    // A migration that fills a column passes.
    s.exec("UPDATE content_note SET title = title").await;

    // Restored: a draft, never a page.
    let r = st.unarchive("note", live.id, v - 1, who).await;
    assert!(matches!(r, Err(SaveError::Conflict { .. })), "{r:?}");
    let back = st.unarchive("note", live.id, v, who).await.unwrap();
    assert_eq!((back.status, back.version), (Status::Draft, v + 1));
    refused(
        st.unarchive("note", live.id, back.version, who).await,
        "not in the archive",
    );
    st.save("note", live.id, back.version, &publish, who)
        .await
        .unwrap();

    // A singleton has no archive.
    let one = st.create("about", &title("Us"), who).await.unwrap();
    refused(
        st.archive("about", one.id, one.version, who).await,
        "only item",
    );

    // The mark goes with the item.
    let o = st
        .archive("note", other.id, other.version, who)
        .await
        .unwrap();
    st.delete("note", other.id, Some(o.version), who)
        .await
        .unwrap();
    assert_eq!(s.n("SELECT count(*) FROM engine_archived_items").await, 0);

    // Down (the marks go, the items are drafts), and up again.
    let l = s.get(live.id).await;
    st.archive("note", live.id, l.version, who).await.unwrap();
    let file = include_str!("../migrations/postgres/0012_archive.sql");
    let (up, down) = file.split_once("-- migrate:down").unwrap();
    engine_db::testing::exec_sql(s.db(), down).await.unwrap();
    let left = "SELECT count(*) FROM pg_trigger WHERE tgname LIKE 'engine_item_archive%'";
    assert_eq!(s.n(left).await, 0);
    // The function `engine migrate` calls is 0011's again, and works.
    let ensure = "SELECT engine_item_holds_ensure()::bigint";
    assert_eq!(s.n(ensure).await, 0);
    s.exec("UPDATE content_note SET version = version + 1")
        .await;
    engine_db::testing::exec_sql(s.db(), up).await.unwrap();
    assert_eq!(s.n(left).await, 4);
    assert_eq!(s.n(ensure).await, 0);
    assert_eq!(s.n("SELECT count(*) FROM engine_archived_items").await, 0);
    s.t.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rule_archives_then_deletes_and_a_hold_keeps() {
    let Some(s) = Site::new("content_retention").await else {
        return;
    };
    let (st, who) = (&s.store, &s.who);
    let job = Actor::job("engine.cleanup");
    let mut ids = Vec::new();
    for (i, status) in [
        Status::Published,
        Status::Draft,
        Status::Published,
        Status::Published,
        Status::Draft,
    ]
    .into_iter()
    .enumerate()
    {
        ids.push(s.note(&format!("N{i}"), status).await.id);
    }
    // N3 is new; N2 is old, but somebody works on its next version.
    let n2 = s.get(ids[2]).await;
    let ch = Changes::default().set("title", "next");
    st.save("note", n2.id, n2.version, &ch, who).await.unwrap();
    s.exec("UPDATE content_note SET updated_at = now() - interval '40 days' WHERE title <> 'N3'")
        .await;
    let mut tx = s.db().begin().await.unwrap();
    let t = Target::Item("note".into(), ids[0]);
    holds::set(&mut tx, &t, "Case", "a claim", who)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // No rule: nothing.
    let long = Duration::from_secs(60);
    assert!(st.expire(&job, long).await.unwrap().is_empty());

    // The number is asked about; a longer or no rule is not.
    let set = |days, accepted| st.set_retention("note", days, accepted, who);
    let r = set(Some((30, Some(10))), (2, 0)).await;
    let due = Due {
        archive: 3,
        delete: 0,
        held: 0,
    };
    assert!(
        matches!(&r, Err(RuleError::Confirm(d)) if *d == due),
        "{r:?}"
    );
    assert!(matches!(
        set(Some((0, None)), (9, 9)).await,
        Err(RuleError::Days)
    ));
    set(Some((30, Some(10))), (3, 0)).await.unwrap();
    let r = st.set_retention("about", Some((30, None)), (9, 9), who);
    assert!(matches!(r.await, Err(RuleError::Singleton(_))));

    // Out of time at once: nothing, and the next run goes on. Two nodes
    // together do each item once.
    assert!(st.expire(&job, Duration::ZERO).await.unwrap().is_empty());
    let (a, b) = tokio::join!(st.expire(&job, long), st.expire(&job, long));
    let sum = |r: &[engine_content::retention::Ran]| r.iter().map(|x| x.archived).sum::<i64>();
    assert_eq!(sum(&a.unwrap()) + sum(&b.unwrap()), 3);
    assert_eq!(s.listed(Archived::Only).await, [ids[0], ids[1], ids[4]]);
    assert_eq!(s.get(ids[0]).await.status, Status::Draft, "off the site");

    // Ten days in the archive: gone, but for the held one.
    s.exec("UPDATE engine_archived_items SET archived_at = now() - interval '11 days'")
        .await;
    let all = st.retention_all().await.unwrap();
    assert_eq!((all[0].now.delete, all[0].now.held), (2, 1));
    let ran = st.expire(&job, long).await.unwrap();
    assert_eq!(ran[0].deleted, [ids[1], ids[4]]);
    assert_eq!(s.listed(Archived::Any).await, [ids[0], ids[2], ids[3]]);
    assert_eq!(
        s.n("SELECT count(DISTINCT batch) FROM engine_audit WHERE action = 'delete'")
            .await,
        1
    );

    // Taken back: nothing more goes.
    set(None, (0, 0)).await.unwrap();
    s.exec("UPDATE content_note SET updated_at = now() - interval '900 days'")
        .await;
    assert!(st.expire(&job, long).await.unwrap().is_empty());
    s.t.cleanup().await;
}
