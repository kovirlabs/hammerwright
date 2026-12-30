//! `engine retention`: how long form submissions are kept, what the hourly
//! cleanup would delete, and the legal holds that stand (docs: "Retention
//! and legal holds"). Holds are set and lifted in the admin only: it knows
//! who asks, and lifting needs a passkey check.

use anyhow::Result;
use engine_lifecycle::holds;

#[cfg(feature = "forms")]
use {
    engine_forms::FormStore,
    engine_forms::retention::{Expired, RuleError},
    engine_lifecycle::Actor,
    std::path::Path,
    std::time::Duration,
};

#[derive(clap::Subcommand)]
pub enum RetentionCmd {
    /// Each form's rule and what it would delete now, and the legal holds
    /// that stand.
    Status {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Delete the submissions whose time is up now, as the hourly cleanup
    /// job does, and the files only they used.
    #[cfg(feature = "forms")]
    Run {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Only say what would be deleted.
        #[arg(long)]
        dry_run: bool,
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
            let holds = c.rt.block_on(holds::standing(&c.db))?;
            if json {
                #[allow(unused_mut)]
                let mut out = serde_json::json!({ "holds": holds });
                #[cfg(feature = "forms")]
                {
                    out["forms"] = serde_json::to_value(&forms)?;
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
            for h in &holds {
                let id = h.target_id.map(|i| format!(" #{i}")).unwrap_or_default();
                println!(
                    "legal hold `{}` on {} {}{id}, by {} at {}",
                    h.name, h.kind, h.target_type, h.set_by, h.set_at
                );
            }
            println!("({} legal hold(s) stand)", holds.len());
        }
        #[cfg(feature = "forms")]
        RetentionCmd::Run { site, dry_run } => {
            let c = crate::db::connect(&site.site)?;
            c.ensure_migrated()?;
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
            let (done, files) = c.rt.block_on(run(&c.db, &site.site, &who, within))?;
            for e in &done {
                println!(
                    "{}: deleted {} older than {} days",
                    e.form, e.removed, e.days
                );
            }
            let n: i64 = done.iter().map(|e| e.removed).sum();
            println!("Deleted {n} submission(s) and {files} file(s) of deleted ones.");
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

/// Who runs the command: the local user, for the audit log.
#[cfg(feature = "forms")]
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
