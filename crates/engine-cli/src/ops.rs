//! `engine credentials` and `engine flags`: the site's encrypted
//! credentials and its feature flags (DECISIONS.md, "Agency operations").

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read as _};
use std::path::Path;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use engine_core::builder;
use engine_lifecycle::credentials;
use engine_lifecycle::flags;
use engine_lifecycle::sitekey::{KEY_ENV, SiteKey};

use crate::db::connect;

#[derive(Subcommand)]
pub enum CredentialsCmd {
    /// Open the credentials in `$EDITOR` (as TOML); saved encrypted when
    /// the editor closes.
    Edit {
        #[command(flatten)]
        site: crate::SiteArg,
    },
    /// List the credentials' names; with a name, print that one's value.
    Show {
        #[command(flatten)]
        site: crate::SiteArg,
        name: Option<String>,
    },
    /// Set one credential from standard input (for scripts: the value
    /// never appears in the command line or the shell's history).
    Set {
        #[command(flatten)]
        site: crate::SiteArg,
        name: String,
    },
    /// Remove one credential.
    Remove {
        #[command(flatten)]
        site: crate::SiteArg,
        name: String,
    },
}

#[derive(Subcommand)]
pub enum FlagsCmd {
    /// Every flag and its state.
    List {
        #[command(flatten)]
        site: crate::SiteArg,
    },
    /// Turn a flag on (made if it is new).
    On {
        #[command(flatten)]
        site: crate::SiteArg,
        name: String,
    },
    /// Turn a flag off.
    Off {
        #[command(flatten)]
        site: crate::SiteArg,
        name: String,
    },
    /// Forget a flag (it reads as off).
    Delete {
        #[command(flatten)]
        site: crate::SiteArg,
        name: String,
    },
}

/// The site key: `ENGINE_SECRET_KEY`, `[auth] secret_key_file` or the
/// systemd credential, with the previous one if it is set.
pub fn site_key(site: &Path) -> Result<Option<SiteKey>> {
    let (cfg, _) = builder::load_config(site)?;
    let file = |k| {
        let v = cfg.auth.as_ref().and_then(|a| a.get(k));
        v.and_then(|v| v.as_str())
    };
    SiteKey::load(file("secret_key_file"), file("previous_secret_key_file"))
}

pub(crate) fn need_key(site: &Path) -> Result<SiteKey> {
    site_key(site)?.with_context(|| {
        format!(
            "credentials are encrypted with the site key: set {KEY_ENV} (32+ random \
             characters, e.g. `openssl rand -base64 48`) or [auth] secret_key_file"
        )
    })
}

pub fn credentials_cmd(cmd: CredentialsCmd) -> Result<()> {
    match cmd {
        CredentialsCmd::Show { site, name } => {
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            match name {
                None => {
                    let rows = c.rt.block_on(credentials::list(&c.db))?;
                    if rows.is_empty() {
                        println!("no credentials (add some with `engine credentials edit`)");
                    }
                    for r in rows {
                        println!("{}  (changed {})", r.name, r.updated_at.iso());
                    }
                }
                Some(name) => {
                    let key = need_key(&site.site)?;
                    let all =
                        c.rt.block_on(credentials::Credentials::load(&c.db, Some(&key)))?;
                    let v = all
                        .get(&name)
                        .with_context(|| format!("no credential named {name}"))?;
                    println!("{}", v.expose());
                }
            }
        }
        CredentialsCmd::Edit { site } => {
            let key = need_key(&site.site)?;
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            let all =
                c.rt.block_on(credentials::Credentials::load(&c.db, Some(&key)))?;
            let current: BTreeMap<String, String> = all
                .names()
                .map(|n| {
                    (
                        n.to_string(),
                        all.get(n).expect("listed").expose().to_string(),
                    )
                })
                .collect();
            let edited = edit_in_editor(&credentials::to_toml(&current))?;
            let wanted = credentials::from_toml(&edited)?;
            let ch =
                c.rt.block_on(credentials::replace_all(&c.db, &key, &wanted))?;
            report(&ch);
        }
        CredentialsCmd::Set { site, name } => {
            let key = need_key(&site.site)?;
            if std::io::stdin().is_terminal() {
                eprintln!("value for {name} (end with Ctrl-D):");
            }
            let mut value = String::new();
            std::io::stdin().read_to_string(&mut value)?;
            let value = value.strip_suffix('\n').unwrap_or(&value).to_string();
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            let ch = put(&c, &key, &name, value)?;
            report(&ch);
        }
        CredentialsCmd::Remove { site, name } => {
            let key = need_key(&site.site)?;
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            let all =
                c.rt.block_on(credentials::Credentials::load(&c.db, Some(&key)))?;
            if all.get(&name).is_none() {
                bail!("no credential named {name}");
            }
            let wanted: BTreeMap<String, String> = all
                .names()
                .filter(|n| *n != name)
                .map(|n| {
                    (
                        n.to_string(),
                        all.get(n).expect("listed").expose().to_string(),
                    )
                })
                .collect();
            let ch =
                c.rt.block_on(credentials::replace_all(&c.db, &key, &wanted))?;
            report(&ch);
        }
    }
    Ok(())
}

/// Add or change one credential; the others stay as they are.
pub(crate) fn put(
    c: &crate::db::Conn,
    key: &SiteKey,
    name: &str,
    value: String,
) -> Result<credentials::Changes> {
    let all =
        c.rt.block_on(credentials::Credentials::load(&c.db, Some(key)))?;
    let mut wanted: BTreeMap<String, String> = all
        .names()
        .map(|n| {
            (
                n.to_string(),
                all.get(n).expect("listed").expose().to_string(),
            )
        })
        .collect();
    wanted.insert(name.to_string(), value);
    c.rt.block_on(credentials::replace_all(&c.db, key, &wanted))
}

fn report(ch: &credentials::Changes) {
    if ch.is_empty() {
        println!("no change");
        return;
    }
    for (what, names) in [
        ("added", &ch.added),
        ("changed", &ch.changed),
        ("removed", &ch.removed),
    ] {
        if !names.is_empty() {
            println!("{what}: {}", names.join(", "));
        }
    }
    println!("restart the server to use the changes");
}

/// Let the user edit `text` in `$VISUAL`/`$EDITOR` (else `vi`): a file
/// only they can read, in a folder of its own, removed afterwards.
fn edit_in_editor(text: &str) -> Result<String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    // Prefer memory (no plain text on disk) when the system has it.
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "engine-credentials-{}",
        engine_lifecycle::random_hex(8)
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("making {}", dir.display()))?;
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(dir.clone());
    let file = dir.join("credentials.toml");
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?;
        f.write_all(text.as_bytes())?;
    }
    // The editor may carry arguments (`code --wait`): run through the shell.
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&file)
        .status()
        .with_context(|| format!("starting the editor ({editor})"))?;
    if !status.success() {
        bail!("the editor exited with {status}; nothing saved");
    }
    Ok(std::fs::read_to_string(&file)?)
}

pub fn flags_cmd(cmd: FlagsCmd) -> Result<()> {
    let actor = engine_lifecycle::Actor::cli(None);
    match cmd {
        FlagsCmd::List { site } => {
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            let rows = c.rt.block_on(flags::list(&c.db))?;
            if rows.is_empty() {
                println!("no flags (turn one on with `engine flags on NAME`)");
            }
            for f in rows {
                let state = if f.enabled { "on " } else { "off" };
                println!("{state}  {}  (changed {})", f.name, f.updated_at.iso());
            }
        }
        FlagsCmd::On { site, name } => set(&site.site, &actor, &name, true)?,
        FlagsCmd::Off { site, name } => set(&site.site, &actor, &name, false)?,
        FlagsCmd::Delete { site, name } => {
            let c = connect(&site.site)?;
            c.ensure_migrated()?;
            if !c.rt.block_on(flags::delete(&c.db, &actor, &name))? {
                bail!("no flag named {name}");
            }
            println!("deleted {name} (it reads as off)");
        }
    }
    Ok(())
}

fn set(site: &Path, actor: &engine_lifecycle::Actor, name: &str, on: bool) -> Result<()> {
    let c = connect(site)?;
    c.ensure_migrated()?;
    c.rt.block_on(flags::set(&c.db, actor, name, on))?;
    println!(
        "{name} is {} (a running server sees it within {} s)",
        if on { "on" } else { "off" },
        flags::REFRESH.as_secs()
    );
    Ok(())
}
