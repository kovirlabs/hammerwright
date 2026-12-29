//! `engine keys`: the keys that seal account fields (engine_auth::keys;
//! DECISIONS.md, "Sealed account fields").

use std::path::Path;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use engine_auth::Auth;
use engine_auth::sealing::Step;
use engine_lifecycle::keysource::Keyring;

use crate::db::connect;

#[derive(Subcommand)]
pub enum KeysCmd {
    /// What wraps the data keys, whether it answers, and how much of each
    /// field is sealed. Fails when the key source doesn't answer or a data
    /// key's wrapping key is missing.
    Status {
        #[command(flatten)]
        site: crate::SiteArg,
    },
    /// Seal the account fields stored before the site had a key. `engine
    /// serve` does the same when it starts. Can be stopped and run again.
    Seal {
        #[command(flatten)]
        site: crate::SiteArg,
    },
    /// Move an existing site's accounts: seal every address and name,
    /// compare them with the plain ones, then refuse plain ones and clear
    /// them. Run it once every node runs this release. Can be stopped and
    /// run again.
    MoveAccounts {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Seal and compare only: the plain values stay, and `engine
        /// migrate rollback` can still go back.
        #[arg(long, conflicts_with = "back")]
        prepare: bool,
        /// Store every address and name in plain text again.
        #[arg(long)]
        back: bool,
    },
    /// Find accounts by a new random key: hash every address again, then
    /// forget the old key. Can be stopped and run again, while nodes run.
    Reindex {
        #[command(flatten)]
        site: crate::SiteArg,
    },
    /// Finish a change of the site key or the key service's key: wrap every
    /// account's data key with the current one, and seal two-factor secrets
    /// and credentials again. Can be stopped and run again, while nodes run.
    Rotate {
        #[command(flatten)]
        site: crate::SiteArg,
    },
}

const NO_KEY: &str = "no key is set, so account fields are stored in plain text: set \
    ENGINE_SECRET_KEY (32+ random characters, e.g. `openssl rand -base64 48`), [auth] \
    secret_key_file or [auth.key_service]";

fn ring(auth: &Auth) -> Result<&Keyring> {
    auth.user_keys().ring().context(NO_KEY)
}

pub fn keys_cmd(cmd: KeysCmd) -> Result<()> {
    let (KeysCmd::Status { site }
    | KeysCmd::Seal { site }
    | KeysCmd::MoveAccounts { site, .. }
    | KeysCmd::Reindex { site }
    | KeysCmd::Rotate { site }) = &cmd;
    let c = connect(&site.site)?;
    c.ensure_migrated()?;
    let auth = crate::user::auth_for(&site.site, &c.pools)?;
    c.rt.block_on(async {
        match cmd {
            KeysCmd::Status { .. } => status(&auth).await,
            KeysCmd::Seal { .. } => {
                ring(&auth)?;
                let n = auth.user_keys().seal_stored().await?;
                println!("sealed {n} value(s)");
                Ok(())
            }
            KeysCmd::MoveAccounts { prepare, back, .. } => {
                move_accounts(&auth, prepare, back).await
            }
            KeysCmd::Reindex { .. } => {
                ring(&auth)?;
                auth.reindex(&engine_lifecycle::Actor::cli(None), &mut say)
                    .await
                    .context(AGAIN)?;
                println!("Accounts are found by a new key; the old one is gone.");
                Ok(())
            }
            KeysCmd::Rotate { .. } => rotate(&auth).await,
        }
    })
}

const AGAIN: &str = "stopped; what is done stays done, run it again to go on";

fn say(step: Step) -> Result<()> {
    match step {
        Step::Sealed(n) => println!("  {n} sealed"),
        Step::Verified(n) => println!("  {n} compared"),
        Step::Switched => println!("  plain addresses are refused from here on"),
        Step::Cleared(n) => println!("  {n} plain ones cleared"),
        Step::Restored(n) => println!("  {n} stored in plain text"),
        Step::Indexed(n) => println!("  {n} indexed"),
    }
    Ok(())
}

async fn move_accounts(auth: &Auth, prepare: bool, back: bool) -> Result<()> {
    ring(auth)?;
    let actor = engine_lifecycle::Actor::cli(None);
    if back {
        auth.move_accounts_back(&actor, &mut say)
            .await
            .context(AGAIN)?;
        println!("Every address and name is stored in plain text again.");
        return Ok(());
    }
    if !prepare {
        println!("Every node must run this release: the one before can't read moved accounts.");
    }
    auth.move_accounts(&actor, prepare, &mut say)
        .await
        .context(AGAIN)?;
    if prepare {
        println!(
            "Sealed and compared; the plain values are still there. `engine keys move-accounts` \
             clears them."
        );
    } else {
        println!(
            "Moved. Plain addresses stay in older backups, and in the database's files until \
             PostgreSQL's VACUUM reuses the space."
        );
    }
    Ok(())
}

async fn status(auth: &Auth) -> Result<()> {
    let keys = auth.user_keys();
    let mut wrong = Vec::new();
    let mut current = None;
    match keys.ring() {
        None => println!("source      none: {NO_KEY}"),
        Some(r) => {
            println!("source      {}", r.writer().describe());
            match r.writer().current().await {
                Ok(id) => {
                    println!("current     {id}");
                    current = Some(id);
                }
                Err(e) => {
                    println!("current     NOT AVAILABLE: {e:#}");
                    wrong.push("the key source can't wrap");
                }
            }
        }
    }
    let mut old = 0;
    for (id, n) in keys.key_counts().await? {
        let note = if current.as_ref() == Some(&id) {
            ""
        } else if keys.ring().is_some_and(|r| r.reads(&id)) {
            old += n;
            "  (not the current key: `engine keys rotate`)"
        } else {
            wrong.push("some data keys are wrapped by a key this site doesn't have");
            "  (NO KEY FOR IT HERE)"
        };
        println!("data keys   {n} wrapped by {id}{note}");
    }
    let (moved, people) = auth.sealing_status().await?;
    println!(
        "accounts    {}",
        if moved {
            "sealed: plain addresses are refused"
        } else {
            "NOT MOVED: addresses and names are also stored in plain text (`engine keys \
             move-accounts`)"
        }
    );
    for f in people.into_iter().chain(keys.field_counts().await?) {
        println!(
            "field       {}.{}: {} sealed, {} plain",
            f.column.table, f.column.column, f.sealed, f.plain
        );
    }
    if auth
        .config()
        .site_key
        .as_ref()
        .is_some_and(|k| k.has_previous())
        && old == 0
    {
        println!(
            "previous    the previous site key is set: run `engine keys rotate` once more, then \
             remove it"
        );
    }
    if !wrong.is_empty() {
        bail!("{}", wrong.join("; "));
    }
    Ok(())
}

async fn rotate(auth: &Auth) -> Result<()> {
    println!(
        "Wrapping data keys with {}. Every node must already have both keys.",
        ring(auth)?.writer().describe()
    );
    let r = auth
        .rotate_keys(&engine_lifecycle::Actor::cli(None), |n| {
            println!("  {n} done");
            Ok(())
        })
        .await
        .context("the rotation stopped; what is done stays done, run it again to go on")?;
    println!(
        "{} data key(s) now wrapped by {}; sealed again: {} two-factor secret(s), {} \
         credential(s)",
        r.keys.rewrapped, r.keys.to, r.totp, r.credentials
    );
    if !r.keys.failed.is_empty() {
        for (id, e) in &r.keys.failed {
            eprintln!("  account {id}: {e}");
        }
        bail!(
            "{} data key(s) could not be unwrapped and stay as they were: keep the previous key",
            r.keys.failed.len()
        );
    }
    println!("The previous key is needed only for backups made before now.");
    Ok(())
}

/// `engine doctor`'s lines on the account fields.
pub fn doctor_report(site: &Path) -> String {
    const HEAD: &str = "  user fields";
    let checked = || -> Result<String> {
        let c = connect(site)?;
        let auth = crate::user::auth_for(site, &c.pools)?;
        let Some(ring) = auth.user_keys().ring() else {
            return Ok(format!("{HEAD} PLAIN: {NO_KEY}\n"));
        };
        c.rt.block_on(async {
            let mut out = format!("{HEAD} sealed with {}\n", ring.writer().describe());
            if let Err(e) = ring.writer().current().await {
                out.push_str(&format!("{HEAD} KEY NOT AVAILABLE: {e:#}\n"));
            }
            let plain: i64 = auth
                .user_keys()
                .field_counts()
                .await
                .context("the tables aren't there yet (`engine migrate`)")?
                .iter()
                .map(|f| f.plain)
                .sum();
            if plain > 0 {
                out.push_str(&format!(
                    "{HEAD} {plain} value(s) STILL PLAIN from before the key: `engine keys seal`\n"
                ));
            }
            let (_, people) = auth.sealing_status().await?;
            if people.iter().any(|f| f.plain > 0) {
                out.push_str(&format!(
                    "{HEAD} ADDRESSES AND NAMES STILL PLAIN: `engine keys move-accounts`, once \
                     every node runs this release\n"
                ));
            }
            for (id, n) in auth.user_keys().key_counts().await? {
                if !ring.reads(&id) {
                    out.push_str(&format!(
                        "{HEAD} {n} data key(s) wrapped by {id}, which this site has NO KEY \
                         for: set the previous site key and run `engine keys rotate`\n"
                    ));
                }
            }
            Ok(out)
        })
    };
    checked().unwrap_or_else(|e| format!("{HEAD} not checked: {e:#}\n"))
}
