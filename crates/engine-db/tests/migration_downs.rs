//! Every engine migration (`crates/*/migrations/**/*.sql`) has a down step,
//! so `engine migrate rollback` can undo it. Read with the runner's own
//! parser; needs no database.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use engine_db::migrate::{Migration, Step};

/// Released without a down step before this check existed. Closed: a new
/// migration gets a down step instead of a line here.
const WITHOUT: &[&str] = &[
    "engine-admin/migrations/postgres/workflow_0001_workflow.sql",
    "engine-api/migrations/postgres/0001_tokens.sql",
    "engine-auth/migrations/postgres/0001_accounts.sql",
    "engine-auth/migrations/postgres/0002_verification.sql",
    "engine-auth/migrations/postgres/0003_preferences.sql",
    "engine-auth/migrations/postgres/0004_passkeys.sql",
    "engine-auth/migrations/postgres/0005_signin.sql",
    "engine-auth/migrations/postgres/0006_policy.sql",
    "engine-auth/migrations/postgres/0007_control_challenges.sql",
    "engine-auth/migrations/postgres/0008_recovery_backup.sql",
    "engine-auth/migrations/postgres/0009_recheck.sql",
    "engine-auth/migrations/postgres/0010_door.sql",
    "engine-auth/migrations/postgres/0011_notify.sql",
    "engine-auth/migrations/postgres/0012_uniform_signin.sql",
    "engine-auth/migrations/postgres/oidc_0001_identities.sql",
    "engine-auth/migrations/postgres/orgs_0001_organisations.sql",
    "engine-auth/migrations/postgres/orgs_0002_row_security.sql",
    "engine-auth/migrations/postgres/roles_0001_roles.sql",
    "engine-auth/migrations/postgres/roles_0002_object_grants.sql",
    "engine-auth/migrations/postgres/roles_0003_role_set.sql",
    "engine-auth/migrations/postgres/roles_0004_one_role.sql",
    "engine-auth/migrations/postgres/roles_0005_host_code.sql",
    "engine-content/migrations/postgres/0001_base.sql",
    "engine-content/migrations/postgres/0002_term_index.sql",
    "engine-content/migrations/postgres/0003_redirects.sql",
    "engine-forms/migrations/postgres/0001_forms.sql",
    "engine-forms/migrations/postgres/0002_form_spool.sql",
    "engine-forms/migrations/postgres/0003_moderation.sql",
    "engine-jobs/migrations/postgres/0001_jobs.sql",
    "engine-jobs/migrations/postgres/0002_once.sql",
    "engine-jobs/migrations/postgres/0003_once_summary.sql",
    "engine-lifecycle/migrations/0001_audit.sql",
    "engine-lifecycle/migrations/0002_batch.sql",
    "engine-lifecycle/migrations/0003_locale.sql",
    "engine-lifecycle/migrations/0004_ops.sql",
    "engine-mail/migrations/postgres/0001_mail.sql",
    "engine-media/migrations/postgres/0001_media.sql",
    "engine-media/migrations/postgres/0003_quarantine.sql",
    "engine-payments/migrations/postgres/0001_payments.sql",
    "engine-payments/migrations/postgres/0002_settlement.sql",
    "engine-payments/migrations/postgres/0003_donations.sql",
    "engine-payments/migrations/postgres/0004_subscriptions.sql",
    "engine-payments/migrations/postgres/0005_subscription_rows.sql",
    "engine-publish/migrations/postgres/0001_tag_index.sql",
    "engine-search/migrations/postgres/0001_search.sql",
    "engine-search/migrations/postgres/0002_unlogged.sql",
    "engine-search/migrations/postgres/0003_tsv_inline.sql",
    "engine-search/migrations/postgres/0004_locale.sql",
    "engine-webhooks/migrations/0001_deliveries.sql",
];

fn sql_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            sql_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "sql") {
            out.push(p);
        }
    }
}

/// Whether the file has a down step that does something (more than blank
/// lines and comments).
fn has_down(name: &str, text: &str) -> bool {
    let m = Migration::parse(name.to_string(), text).unwrap_or_else(|e| panic!("{name}: {e:#}"));
    matches!(m.down, Some(Step::Sql(sql)) if sql
        .lines()
        .any(|l| !l.trim().is_empty() && !l.trim().starts_with("--")))
}

#[test]
fn every_engine_migration_has_a_down_step() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for e in std::fs::read_dir(crates).unwrap() {
        let dir = e.unwrap().path().join("migrations");
        if dir.is_dir() {
            sql_files(&dir, &mut files);
        }
    }
    let mut missing = BTreeSet::new();
    for f in &files {
        let name = f.strip_prefix(crates).unwrap().to_str().unwrap();
        if !has_down(name, &std::fs::read_to_string(f).unwrap()) {
            missing.insert(name.to_string());
        }
    }
    let listed: BTreeSet<String> = WITHOUT.iter().map(|s| s.to_string()).collect();

    let new: Vec<_> = missing.difference(&listed).collect();
    assert!(
        new.is_empty(),
        "these migrations have no down step, so `engine migrate rollback` can't undo them:\n\
         {new:#?}\n\
         Fix: end each file with a line `-- migrate:down` followed by the SQL that undoes it."
    );
    let stale: Vec<_> = listed.difference(&missing).collect();
    assert!(
        stale.is_empty(),
        "these are in WITHOUT (crates/engine-db/tests/migration_downs.rs) but have a down step \
         or are gone; take them off the list:\n{stale:#?}"
    );
}

#[test]
fn an_empty_down_step_does_not_count() {
    assert!(!has_down("x", "CREATE TABLE a (x int);\n"));
    assert!(!has_down(
        "x",
        "CREATE TABLE a (x int);\n-- migrate:down\n\n"
    ));
    assert!(!has_down(
        "x",
        "CREATE TABLE a (x int);\n-- migrate:down\n-- nothing\n"
    ));
    assert!(has_down(
        "x",
        "CREATE TABLE a (x int);\n-- migrate:down\nDROP TABLE a;\n"
    ));
}
