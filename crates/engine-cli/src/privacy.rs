//! `engine privacy`, and the job behind `/admin/privacy/` and
//! `/account/privacy/` (docs: "Privacy"): what `engine_auth::privacy` needs
//! from the rest of the binary, which is every compiled crate's register of
//! personal data, the zip and the copy of the erasure list beside the
//! backups.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use engine_auth::Auth;
use engine_auth::privacy::{Erased, Keep, Person, Report};
use engine_db::privacy::Part;
use engine_jobs::Handlers;
use engine_lifecycle::Actor;

use crate::SiteArg;
use crate::backup::Backup;
use crate::db::connect;

/// Whose data.
#[derive(Args)]
#[group(required = true, multiple = false)]
pub struct Who {
    /// The person's email address, with an account or not.
    #[arg(long)]
    email: Option<String>,
    /// The number of the person's account.
    #[arg(long)]
    account: Option<i64>,
}

#[derive(Subcommand)]
pub enum PrivacyCmd {
    /// Write everything held about one person to a zip of JSON files with
    /// an index page (readable by you only).
    Export {
        #[command(flatten)]
        site: SiteArg,
        #[command(flatten)]
        who: Who,
        /// The file to write; it must not exist.
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
    /// List what an erasure would delete, unlink and keep. With --yes,
    /// erase. One that stopped half way is finished by running it again.
    Erase {
        #[command(flatten)]
        site: SiteArg,
        #[command(flatten)]
        who: Who,
        /// Erase now. This can't be undone.
        #[arg(long)]
        yes: bool,
    },
    /// After restoring a backup: erase again everybody who was erased since
    /// it was taken. Reads the list in the database, the copy beside the
    /// backups and --list. Run it before the site serves again.
    Reapply {
        #[command(flatten)]
        site: SiteArg,
        /// A list written by `engine privacy erased`.
        #[arg(long, value_name = "FILE")]
        list: Option<PathBuf>,
        /// Also take entries beside the backups that are not encrypted
        /// although `[backup] encrypt` is on (from before it was).
        #[arg(long)]
        allow_plain: bool,
    },
    /// Print the list of erased people as JSON lines: account numbers and
    /// keyed hashes, no address. Keep a copy where your database backups
    /// are if you don't use `engine backup`.
    Erased {
        #[command(flatten)]
        site: SiteArg,
    },
}

/// The register of personal data of every crate in this build, and the
/// app's own.
pub fn parts() -> Vec<Part> {
    let mut v = vec![engine_db::privacy::PART];
    v.extend(engine_auth::privacy_part::parts());
    v.push(engine_lifecycle::privacy_part::PART);
    v.push(engine_content::privacy_part::PART);
    v.push(engine_jobs::privacy_part::PART);
    v.push(engine_webhooks::privacy_part::PART);
    #[cfg(feature = "publish")]
    v.push(engine_publish::privacy_part::PART);
    #[cfg(feature = "workflow")]
    v.push(engine_admin::privacy_part::PART);
    #[cfg(feature = "forms")]
    v.push(engine_forms::privacy_part::PART);
    #[cfg(feature = "media")]
    v.push(engine_media::privacy_part::PART);
    #[cfg(feature = "search")]
    v.push(engine_search::privacy_part::PART);
    #[cfg(feature = "api")]
    v.extend(engine_api::privacy_part::parts());
    #[cfg(feature = "payments")]
    v.push(engine_payments::privacy_part::PART);
    #[cfg(feature = "mail")]
    v.push(engine_mail::privacy_part::PART);
    v.extend(crate::app::registry().server.personal.iter().copied());
    v
}

/// Writes entries beside the backups, on a site that makes them.
fn keep(site: &Path) -> Result<Option<Keep>> {
    if !Backup::configured(site)? {
        return Ok(None);
    }
    let site = site.to_path_buf();
    Ok(Some(Arc::new(move |e: Erased| {
        let site = site.clone();
        Box::pin(async move {
            let b = tokio::task::spawn_blocking(move || Backup::open(&site)).await??;
            b.keep_erasure(&e).await
        })
    })))
}

/// The files only erased submissions used go now, not with the next
/// hourly clean-up.
async fn sweep(site: &Path, auth: &Auth, actor: &Actor) -> Result<()> {
    #[cfg(feature = "forms")]
    crate::retention::run(auth.site(), site, actor, Duration::from_secs(60)).await?;
    let _ = (site, auth, actor, Duration::ZERO);
    Ok(())
}

/// The job of a request ([`engine_admin::privacy::KIND`]).
pub fn register(h: &mut Handlers, site: &Path, auth: Auth) {
    let site = site.to_path_buf();
    h.register(engine_admin::privacy::KIND, move |cx| {
        let (site, auth) = (site.clone(), auth.clone());
        async move {
            let id = cx.payload["request"].as_i64().context("no request")?;
            let keep = keep(&site)?;
            auth.privacy_run(id, &parts(), engine_admin::privacy::zip, keep.as_ref())
                .await?;
            let erased = auth
                .privacy_request(id)
                .await?
                .is_some_and(|r| r.kind == "erase" && r.status == "done");
            if erased {
                sweep(&site, &auth, &Actor::job("privacy.erase")).await?;
            }
            Ok(())
        }
    });
}

fn show(r: &Report) {
    for (action, title) in [
        ("delete", "Deleted"),
        ("unlink", "Kept without the name"),
        ("keep", "Kept"),
    ] {
        println!("{title}:");
        let mut none = true;
        for l in r.lines.iter().filter(|l| l.action == action) {
            none = false;
            println!("  {} ({}): {}", l.what, l.table, l.rows);
            if l.held > 0 {
                println!("    not touched, under a legal hold: {}", l.held);
            }
            if !l.why.is_empty() {
                println!("    {}", l.why);
            }
        }
        if none {
            println!("  nothing");
        }
    }
    if !r.unregistered.is_empty() {
        println!(
            "Tables this site's own code added, which nobody described (look yourself): {}",
            r.unregistered.join(", ")
        );
    }
    for s in &r.stops {
        println!("In the way: {s}");
    }
}

async fn person(auth: &Auth, who: &Who) -> Result<Person> {
    match (&who.email, who.account) {
        (Some(e), _) => auth.person_by_address(e).await,
        (None, Some(id)) => auth
            .person(id)
            .await?
            .with_context(|| format!("there is no account {id}")),
        (None, None) => bail!("give --email or --account"),
    }
}

/// Create `path` for the owner only; never over another file.
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

pub fn privacy_cmd(cmd: PrivacyCmd) -> Result<()> {
    let site = match &cmd {
        PrivacyCmd::Export { site, .. }
        | PrivacyCmd::Erase { site, .. }
        | PrivacyCmd::Reapply { site, .. }
        | PrivacyCmd::Erased { site } => site.site.clone(),
    };
    let conn = connect(&site)?;
    conn.ensure_migrated()?;
    let auth = crate::user::auth_for(&site, &conn.pools)?;
    let actor = Actor::cli(std::env::var("USER").ok().filter(|u| !u.is_empty()));
    let parts = parts();
    conn.rt.block_on(async {
        match cmd {
            PrivacyCmd::Export { who, out, .. } => {
                let p = person(&auth, &who).await?;
                let all = auth.personal_export(&parts, &p).await?;
                write_new(&out, &engine_admin::privacy::zip(&all)?)?;
                engine_lifecycle::audit::record_operator(
                    auth.site(),
                    &actor,
                    "privacy.export",
                    if p.account.is_some() {
                        "user"
                    } else {
                        "person"
                    },
                    &p.account.map(|i| i.to_string()).unwrap_or_default(),
                    serde_json::Map::new(),
                    None,
                    None,
                )
                .await?;
                println!(
                    "Wrote {}: hand it only to the person it is about, then delete it.",
                    out.display()
                );
            }
            PrivacyCmd::Erase { who, yes, .. } => {
                let p = person(&auth, &who).await?;
                if !yes {
                    let plan = auth.erasure_plan(&parts, &p).await?;
                    show(&plan);
                    println!("Nothing was changed. Run it again with --yes to erase.");
                    return Ok(());
                }
                let keep = keep(&site)?;
                match auth
                    .erase_person(&parts, &p, None, None, &actor, keep.as_ref())
                    .await?
                {
                    Ok(done) => {
                        sweep(&site, &auth, &actor).await?;
                        show(&done);
                        println!("Erased.");
                    }
                    Err(plan) => {
                        show(&plan);
                        bail!("nothing was erased: something is in the way");
                    }
                }
            }
            PrivacyCmd::Reapply {
                list, allow_plain, ..
            } => {
                let mut all = auth.erased().await?;
                if Backup::configured(&site)? {
                    all.extend(Backup::open(&site)?.erasures(allow_plain).await?);
                }
                if let Some(f) = list {
                    let text = std::fs::read_to_string(&f)
                        .with_context(|| format!("reading {}", f.display()))?;
                    for (n, l) in text.lines().enumerate().filter(|(_, l)| !l.is_empty()) {
                        all.push(
                            serde_json::from_str(l)
                                .with_context(|| format!("{} line {}", f.display(), n + 1))?,
                        );
                    }
                }
                all.sort_by(|a: &Erased, b| a.key.cmp(&b.key));
                all.dedup_by(|a, b| a.key == b.key);
                let r = auth.reapply_erasures(&parts, &all, &actor).await?;
                sweep(&site, &auth, &actor).await?;
                println!("{} on the list, {} erased again.", all.len(), r.erased);
                if r.unknown_key > 0 {
                    println!(
                        "{} without an account can't be looked for: this database doesn't have \
                         the key their addresses were hashed with. Erase them by address.",
                        r.unknown_key
                    );
                }
                for f in &r.failed {
                    println!("Not erased: {f}");
                }
                if !r.failed.is_empty() {
                    bail!("some erasures were not done again");
                }
            }
            PrivacyCmd::Erased { .. } => {
                for e in auth.erased().await? {
                    println!("{}", serde_json::to_string(&e)?);
                }
            }
        }
        Ok(())
    })
}
