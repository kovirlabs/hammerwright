//! `engine retention`: how long form submissions and content items are kept,
//! what the hourly cleanup would do, and the legal holds that stand (docs:
//! "Retention and legal holds"). Holds are set and lifted in the admin only: it knows
//! who asks, and lifting needs a passkey check.

use anyhow::Result;
use engine_lifecycle::{Actor, holds};
use std::path::Path;
use std::time::Duration;

#[cfg(feature = "content")]
use engine_content::{Store, retention as content};
#[cfg(feature = "forms")]
use {
    engine_forms::FormStore,
    engine_forms::retention::{Expired, RuleError},
};

#[derive(clap::Subcommand)]
pub enum RetentionCmd {
    /// Each form's and content type's rule and what it would do now, and
    /// the legal holds that stand.
    Status {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Do now what the hourly cleanup job does: archive and delete the
    /// content whose time is up, delete the submissions whose time is up
    /// and the files only they used.
    Run {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Only say what would be archived and deleted.
        #[arg(long)]
        dry_run: bool,
    },
    /// Set a content type's rule: archive items nobody changed for a number
    /// of days and, if you want, delete them a number of days after they
    /// were archived. It says first how many items the next cleanup would
    /// take, unless you accept that number.
    #[cfg(feature = "content")]
    Content {
        #[command(flatten)]
        site: crate::SiteArg,
        #[arg(value_name = "TYPE")]
        type_name: String,
        /// Archive an item this long after its last change.
        #[arg(long, value_name = "DAYS", required_unless_present = "off")]
        archive_after: Option<i32>,
        /// Delete an archived item this long after it was archived
        /// (default: never).
        #[arg(long, value_name = "DAYS", requires = "archive_after")]
        delete_after: Option<i32>,
        /// The number of items you accept to be archived at once.
        #[arg(long, value_name = "NUMBER", default_value_t = 0)]
        accept_archive: i64,
        /// The number of items you accept to be deleted at once.
        #[arg(long, value_name = "NUMBER", default_value_t = 0)]
        accept_delete: i64,
        /// Remove the rule: items are kept as they are.
        #[arg(long, conflicts_with_all = ["archive_after", "delete_after"])]
        off: bool,
    },
    /// Put a form file's `retention_days` into force. Without --delete it
    /// says how many submissions would go.
    #[cfg(feature = "forms")]
    Confirm {
        #[command(flatten)]
        site: crate::SiteArg,
        /// The form's name.
        form: String,
        /// The number of submissions you accept to lose, as shown without
        /// this.
        #[arg(long, value_name = "NUMBER")]
        delete: Option<i64>,
    },
}

pub fn retention_cmd(cmd: RetentionCmd) -> Result<()> {
    match cmd {
        RetentionCmd::Status { site, json } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            #[cfg(feature = "forms")]
            let forms = {
                let files = engine_forms::load_files(&site.site)?;
                let store = FormStore::new(c.db.clone());
                c.rt.block_on(store.retention_all(&files))?
            };
            #[cfg(feature = "content")]
            let types = {
                let store = content_store(&c.db, &site.site)?;
                c.rt.block_on(store.retention_all())?
            };
            let holds = c.rt.block_on(holds::standing(&c.db))?;
            if json {
                #[allow(unused_mut)]
                let mut out = serde_json::json!({ "holds": holds });
                #[cfg(feature = "forms")]
                {
                    out["forms"] = serde_json::to_value(&forms)?;
                }
                #[cfg(feature = "content")]
                {
                    out["content"] = serde_json::to_value(&types)?;
                }
                println!("{out}");
                return Ok(());
            }
            #[cfg(feature = "forms")]
            for f in &forms {
                let rule = match &f.rule {
                    None => "kept".to_string(),
                    Some(r) => format!(
                        "deleted after {} days (by {}, {}): {} due, {} held",
                        r.days, r.set_by, r.source, f.now.due, f.now.held
                    ),
                };
                println!("{:<24} {:>7} submission(s)  {rule}", f.form, f.submissions);
                if let Some(d) = f.waiting {
                    println!(
                        "{:<24} waiting: forms/{}.toml asks for {d} days, which would delete {}: \
                         `engine retention confirm {}`",
                        "", f.form, f.then.due, f.form
                    );
                }
            }
            #[cfg(feature = "content")]
            for s in &types {
                let rule = match &s.rule {
                    None => "kept".to_string(),
                    Some(r) => format!(
                        "{} (by {}): {}",
                        rule_text(r.archive_days, r.delete_days),
                        r.set_by.as_deref().unwrap_or("-"),
                        due_text(&s.now)
                    ),
                };
                println!(
                    "{:<24} {:>7} in the archive  {rule}",
                    s.item_type, s.archived
                );
            }
            for h in &holds {
                let id = h.target_id.map(|i| format!(" #{i}")).unwrap_or_default();
                println!(
                    "legal hold `{}` on {} {}{id}, by {} at {}",
                    h.name, h.kind, h.target_type, h.set_by, h.set_at
                );
            }
            println!("({} legal hold(s) stand)", holds.len());
        }
        RetentionCmd::Run { site, dry_run } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            #[cfg(feature = "content")]
            if dry_run {
                let store = content_store(&c.db, &site.site)?;
                for s in c.rt.block_on(store.retention_all())? {
                    if let Some(r) = &s.rule {
                        println!(
                            "{}: {} ({})",
                            s.item_type,
                            due_text(&s.now),
                            rule_text(r.archive_days, r.delete_days)
                        );
                    }
                }
            }
            #[cfg(not(feature = "forms"))]
            if dry_run {
                println!("Nothing was changed.");
                return Ok(());
            }
            #[cfg(feature = "forms")]
            if dry_run {
                let files = engine_forms::load_files(&site.site)?;
                let store = FormStore::new(c.db.clone());
                let mut n = 0;
                for f in c.rt.block_on(store.retention_all(&files))? {
                    let Some(days) = f.next_days(files.get(&f.form)) else {
                        continue;
                    };
                    let due = c.rt.block_on(store.due(&f.form, days))?;
                    println!(
                        "{}: {} older than {days} days would be deleted, {} held",
                        f.form, due.due, due.held
                    );
                    n += due.due;
                }
                println!("{n} submission(s) would be deleted. Nothing was changed.");
                return Ok(());
            }
            let who = local();
            let within = Duration::from_secs(u64::from(u32::MAX));
            #[cfg(feature = "content")]
            for e in
                c.rt.block_on(run_content(&c.db, &site.site, &who, within))?
            {
                println!(
                    "{}: archived {} and deleted {} item(s), {} refused",
                    e.item_type,
                    e.archived,
                    e.deleted.len(),
                    e.refused
                );
            }
            #[cfg(feature = "forms")]
            let (done, files) = c.rt.block_on(run(&c.db, &site.site, &who, within))?;
            #[cfg(feature = "forms")]
            {
                for e in &done {
                    println!(
                        "{}: deleted {} older than {} days",
                        e.form, e.removed, e.days
                    );
                }
                let n: i64 = done.iter().map(|e| e.removed).sum();
                println!("Deleted {n} submission(s) and {files} file(s) of deleted ones.");
            }
        }
        #[cfg(feature = "content")]
        RetentionCmd::Content {
            site,
            type_name,
            archive_after,
            delete_after,
            accept_archive,
            accept_delete,
            off: _,
        } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            let store = content_store(&c.db, &site.site)?;
            let days = archive_after.map(|a| (a, delete_after));
            let who = local();
            let set = store.set_retention(&type_name, days, (accept_archive, accept_delete), &who);
            match c.rt.block_on(set) {
                Ok(()) => match days {
                    Some((a, d)) => println!("`{type_name}`: {}.", rule_text(a, d)),
                    None => println!("`{type_name}`: items are kept as they are."),
                },
                Err(content::RuleError::Confirm(due)) => anyhow::bail!(
                    "at the next cleanup: {} of `{type_name}`; nothing was changed. To accept, \
                     add: --accept-archive {} --accept-delete {}",
                    due_text(&due),
                    due.archive,
                    due.delete
                ),
                Err(e) => return Err(e.into()),
            }
        }
        #[cfg(feature = "forms")]
        RetentionCmd::Confirm { site, form, delete } => {
            let files = engine_forms::load_files(&site.site)?;
            let Some(days) = files.get(&form).and_then(|d| d.retention_days) else {
                anyhow::bail!("forms/{form}.toml has no `retention_days` to confirm");
            };
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
            let store = FormStore::new(c.db.clone());
            let who = local();
            let set = store.set_rule(&form, Some(days as i32), "file", delete, &who);
            match c.rt.block_on(set) {
                Ok(()) => println!("Submissions of `{form}` are deleted after {days} days."),
                Err(RuleError::Confirm { would_go }) => anyhow::bail!(
                    "this would delete {would_go} submission(s) of `{form}` older than {days} \
                     days at the next cleanup; nothing was changed. To accept: \
                     `engine retention confirm {form} --delete {would_go}`"
                ),
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

#[cfg(feature = "content")]
fn rule_text(archive: i32, delete: Option<i32>) -> String {
    match delete {
        Some(d) => format!(
            "archived {archive} days after the last change, deleted {d} days after archiving"
        ),
        None => format!("archived {archive} days after the last change"),
    }
}

#[cfg(feature = "content")]
fn due_text(d: &content::Due) -> String {
    format!(
        "{} would be archived, {} would be deleted, {} held",
        d.archive, d.delete, d.held
    )
}

#[cfg(feature = "content")]
fn content_store(db: &engine_db::Db, site: &Path) -> Result<Store> {
    let reg = engine_content::Registry::load(site)?;
    Ok(Store::new(db.clone(), std::sync::Arc::new(reg)))
}

/// One run over the content types with a rule.
#[cfg(feature = "content")]
pub(crate) async fn run_content(
    db: &engine_db::Db,
    site: &Path,
    actor: &Actor,
    within: Duration,
) -> Result<Vec<content::Ran>> {
    let (d, s) = (db.clone(), site.to_path_buf());
    let store = tokio::task::spawn_blocking(move || content_store(&d, &s)).await??;
    let done = store.expire(actor, within).await?;
    // As after a delete in the admin: grants on items that are gone.
    #[cfg(feature = "roles")]
    for e in &done {
        for id in &e.deleted {
            engine_auth::objects::forget_item(db, &e.item_type, *id).await?;
        }
    }
    Ok(done)
}

/// Who runs the command: the local user, for the audit log.
fn local() -> Actor {
    Actor::cli(std::env::var("USER").ok().filter(|u| !u.is_empty()))
}

/// One run: the submissions whose time is up, then the files only deleted
/// submissions used. What each form lost, and the number of files.
#[cfg(feature = "forms")]
pub(crate) async fn run(
    db: &engine_db::Db,
    site: &Path,
    actor: &Actor,
    within: Duration,
) -> Result<(Vec<Expired>, u64)> {
    let store = FormStore::new(db.clone());
    let files = engine_forms::load_files(site)?;
    let done = store.expire(&files, actor, within).await?;
    #[cfg(feature = "media")]
    let n = {
        // Opening the store reads files and may set up a bucket client.
        let (site, db) = (site.to_path_buf(), db.clone());
        let media = tokio::task::spawn_blocking(move || crate::media::store(&site, &db)).await??;
        store.sweep_files(&media).await?
    };
    #[cfg(not(feature = "media"))]
    let n = 0;
    Ok((done, n))
}
