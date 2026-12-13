//! Organisations as federation-ready records (D004, D036) on a real
//! database: an upgraded v0.0.9a database backfills organisations and
//! memberships; the request role's writes are stamped while row-level
//! security still keeps organisations apart; a row goes into the versioned,
//! signed sync format; accounts, sessions, invitations and the audit log
//! get no records columns (nor do jobs: engine-jobs adopts nothing); the
//! rollback drops them again. Needs ENGINE_TEST_DATABASE_URL; skipped
//! otherwise.

#![cfg(feature = "organisations")]

use engine_db::records::{self, CellId, Hlc};
use engine_db::sql::raw;
use engine_db::sync_format::{CellSigner, Envelope, FORMAT_VERSION, SyncRecord};
use engine_db::testing::{TestDb, query_i64, query_text};
use engine_db::{Scope, migrate, query};
use ring::signature::{Ed25519KeyPair, KeyPair};

const RECORDS: &str = "organisations/0003_records";
const COLUMNS: &str = "'record_id', 'origin_cell', 'hlc', 'deleted', 'owner', 'published'";

/// How many of the records columns `table` has.
async fn records_columns(db: &engine_db::Db, table: &str) -> i64 {
    query_i64(
        db,
        &format!(
            "SELECT count(*) FROM pg_attribute WHERE attrelid = '{table}'::regclass
                 AND attname IN ({COLUMNS}) AND NOT attisdropped"
        ),
    )
    .await
    .unwrap()
}

struct TestCell(CellId, Ed25519KeyPair);

impl CellSigner for TestCell {
    fn cell(&self) -> CellId {
        self.0
    }
    fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.1.sign(message).as_ref().to_vec()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn organisations_are_records_and_row_security_holds() {
    let Some(mut t) = TestDb::create("org_records").await else {
        return;
    };
    // The audit log first, so the rollback below stops at the records.
    let mut all = engine_lifecycle::migrations();
    all.extend(engine_auth::migrations());
    assert!(all.iter().any(|m| m.id == "records/0001_cell"));
    // A v0.0.9a database: everything up to the organisations' records.
    let before: Vec<_> = all.iter().filter(|m| m.id != RECORDS).cloned().collect();
    migrate::apply(&t.db, &before).await.unwrap();
    raw(
        &t.db,
        "INSERT INTO engine_users (email, name, password_hash, created_at, updated_at)
             VALUES ('a@example.org', '', '', now(), now()), ('b@example.org', '', '', now(), now());
         INSERT INTO engine_organisations (id, name, created_at, updated_at)
             VALUES (1, 'A', '2026-01-02T03:04:05.678Z', '2026-02-03T04:05:06.789Z'),
                    (2, 'B', now(), now());
         INSERT INTO engine_org_members (org_id, user_id, role, joined_at) VALUES
             (1, 1, 'owner', '2026-01-05T00:00:00Z'), (2, 2, 'owner', now());
         INSERT INTO engine_org_invitations (token_hash, org_id, email, role, created_at, expires_at)
             VALUES (decode(repeat('aa', 32), 'hex'), 1, 'x@example.org', 'member', now(), now() + interval '1 day');",
    )
    .await
    .unwrap();

    // The upgrade backfills both tables, as this cell, unpublished.
    migrate::apply(&t.db, &all).await.unwrap();
    let cell = records::cell(&t.db).await.unwrap();
    for table in ["engine_organisations", "engine_org_members"] {
        assert_eq!(records_columns(&t.db, table).await, 6, "{table}");
        let wrong = query_i64(
            &t.db,
            &format!(
                "SELECT count(*) FROM {table} WHERE record_id IS NULL OR hlc IS NULL
                     OR origin_cell <> '{}' OR deleted OR published",
                cell.id
            ),
        )
        .await
        .unwrap();
        assert_eq!(wrong, 0, "{table}");
    }
    // Ids and clocks from the rows' own times.
    let id = query_text(
        &t.db,
        "SELECT record_id::text FROM engine_organisations WHERE id = 1",
    )
    .await
    .unwrap();
    assert_eq!(
        i64::from_str_radix(&id.replace('-', "")[..12], 16).unwrap(),
        1_767_323_045_678
    );
    let hlc = Hlc(
        query_i64(&t.db, "SELECT hlc FROM engine_organisations WHERE id = 1")
            .await
            .unwrap(),
    );
    assert_eq!(hlc.wall_ms(), 1_770_091_506_789);

    // Cell-local and account tables get none of the columns (D036).
    for table in [
        "engine_users",
        "engine_sessions",
        "engine_org_invitations",
        "engine_audit",
    ] {
        assert_eq!(records_columns(&t.db, table).await, 0, "{table}");
    }

    // The request role: writes are stamped, and row-level security still
    // keeps each organisation's rows to itself.
    let app = t.request_role().await.unwrap();
    let mut tx = app.begin_scoped(Scope::org(1)).await.unwrap();
    query("INSERT INTO engine_org_members (org_id, user_id, role, joined_at) VALUES (1, 2, 'member', now())")
        .execute(&mut tx)
        .await
        .unwrap();
    let seen: Vec<(i64, bool)> = query(
        "SELECT org_id, record_id IS NOT NULL AND hlc > 0 AND origin_cell IS NOT NULL
             FROM engine_org_members ORDER BY org_id, user_id",
    )
    .fetch_all(&mut tx)
    .await
    .unwrap();
    assert_eq!(seen, vec![(1, true), (1, true)]);
    assert!(
        query("INSERT INTO engine_org_members (org_id, user_id, role, joined_at) VALUES (2, 1, 'member', now())")
            .execute(&mut tx)
            .await
            .is_err()
    );
    drop(tx);
    let mut tx = app.begin_scoped(Scope::org(1)).await.unwrap();
    assert_eq!(
        query("UPDATE engine_org_members SET deleted = true WHERE org_id = 2")
            .execute(&mut tx)
            .await
            .unwrap(),
        0
    );
    drop(tx);
    let mut tx = app.begin_scoped(Scope::default()).await.unwrap();
    let n: (i64,) = query("SELECT count(*) FROM engine_org_members")
        .fetch_one(&mut tx)
        .await
        .unwrap();
    assert_eq!(n.0, 0);
    drop(tx);
    // An update keeps the identity and moves the clock.
    let before_hlc = hlc.0;
    query("UPDATE engine_organisations SET name = 'A2', updated_at = now() WHERE id = 1")
        .execute(&app)
        .await
        .unwrap();
    assert_eq!(
        query_text(
            &t.db,
            "SELECT record_id::text FROM engine_organisations WHERE id = 1"
        )
        .await
        .unwrap(),
        id
    );
    let hlc = query_i64(&t.db, "SELECT hlc FROM engine_organisations WHERE id = 1")
        .await
        .unwrap();
    assert!(hlc > before_hlc);

    // Into the versioned, signed sync format like other site data.
    let (rid, origin, hlc, owner, published, payload): (
        String,
        String,
        i64,
        Option<i64>,
        bool,
        serde_json::Value,
    ) = query(format!(
        "SELECT record_id::text, origin_cell::text, hlc, owner, published,
                to_jsonb(o) - ARRAY[{COLUMNS}]
             FROM engine_organisations o WHERE id = 1"
    ))
    .fetch_one(&t.db)
    .await
    .unwrap();
    assert_eq!(payload["name"], "A2");
    let record = SyncRecord::row(
        "engine_organisations",
        &rid,
        CellId::parse(&origin).unwrap(),
        Hlc(hlc),
        owner,
        published,
        payload,
    );
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let signer = TestCell(cell.id, Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap());
    let sealed = Envelope::seal(record.clone(), &signer).unwrap();
    let opened = Envelope::open(&sealed.to_json(), signer.1.public_key().as_ref()).unwrap();
    assert_eq!(opened.format, FORMAT_VERSION);
    assert_eq!(opened.record.record_id, record.record_id);
    assert!(!opened.record.published);

    // Reversible.
    migrate::rollback(&t.db, &all, Some("records/0001_cell"))
        .await
        .unwrap();
    for table in ["engine_organisations", "engine_org_members"] {
        assert_eq!(records_columns(&t.db, table).await, 0, "{table}");
    }
    migrate::apply(&t.db, &all).await.unwrap();
    assert_eq!(records_columns(&t.db, "engine_org_members").await, 6);
    t.cleanup().await;
}
