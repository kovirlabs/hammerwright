//! `engine control` and `engine admin break-glass`: the control room's
//! levers from a shell on the host. Both use the host credential and the
//! control socket, never the database, so they work while it is down.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::Subcommand;

use super::levers::Lever;
use super::socket::{self, Op};
use super::{Saved, key};

/// `engine control`'s levers.
#[derive(Subcommand)]
pub enum LeverCmd {
    /// Every reading as text: compartments, gauges, the levers' state.
    Status,
    /// Switch a compartment off (its routes answer "temporarily
    /// unavailable", its jobs wait).
    SwitchOff {
        compartment: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Bring a compartment back: switched on, its breaker closed, or
    /// started now.
    BringBack { compartment: String },
    /// normal, read-only or files-only (published files only).
    Mode { mode: String },
    /// Set the shedding level by hand (0 to 4; 0 lets the monitor decide).
    Shed { level: u8 },
    /// Pause jobs, publishing or editing.
    Pause { what: String },
    /// Resume jobs, publishing or editing.
    Resume { what: String },
    /// Requests a second per address (0: no limit).
    RateLimit { per_second: u32 },
    /// Block an address or a network (203.0.113.0/24).
    Block { net: String },
    /// Let an address or a network in again.
    Unblock { net: String },
    /// The "under attack" check for every visitor: on or off.
    Challenge { on: String },
    /// Hold automatic recovery (on) or let it run (off).
    Hold { on: String },
    /// Sign every account out and revoke every API token.
    RevokeAll,
    /// New host credential and "under attack" pass key.
    RotateSecrets,
    /// Roll back to the previous release (not available yet).
    Rollback,
    /// Purge everything at the CDN.
    PurgeCdn,
    /// Approve a lever waiting for a second operator.
    Approve { id: String },
    /// The fault-injection suite: put a fault into a compartment, or
    /// `clear` it (debug builds with `fault-injection` only).
    #[command(hide = true)]
    Fault { compartment: String, fault: String },
    /// A software passkey for the control room's acceptance check: enrol
    /// one for an account, or sign a door's or a lever's options with it.
    /// Debug builds with `fault-injection` only, never a release.
    #[cfg(all(feature = "fault-injection", feature = "auth", debug_assertions))]
    #[command(hide = true, subcommand)]
    Softkey(SoftkeyCmd),
}

/// `engine control softkey` (fault-injection builds only).
#[cfg(all(feature = "fault-injection", feature = "auth", debug_assertions))]
#[derive(Subcommand)]
pub enum SoftkeyCmd {
    /// Register a new software passkey for `email`, kept in `file`
    /// (private key included; 0600).
    Enrol { email: String, file: PathBuf },
    /// Answer the options JSON on standard input with the key in `file`;
    /// prints the credential JSON a browser would post.
    Sign { file: PathBuf },
}

#[cfg(all(feature = "fault-injection", feature = "auth", debug_assertions))]
fn softkey_cmd(site: &Path, cmd: SoftkeyCmd) -> Result<()> {
    use anyhow::Context as _;
    use engine_auth::webauthn::softkey::SoftKey;
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let write = |file: &Path, key: &SoftKey, origin: &str| -> Result<()> {
        let mut v = key.save();
        v["origin"] = origin.into();
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(file)
            .with_context(|| format!("writing {}", file.display()))?;
        std::io::Write::write_all(&mut f, v.to_string().as_bytes())?;
        Ok(())
    };
    match cmd {
        SoftkeyCmd::Enrol { email, file } => {
            let conn = crate::db::connect(site)?;
            let auth = crate::user::auth_for(site, conn.db.clone())?;
            let origin = auth.relying_party()?.origin;
            let key = conn.rt.block_on(async {
                let user = auth
                    .user_by_email(&email)
                    .await?
                    .with_context(|| format!("no account {email}"))?;
                let opts = auth.passkey_creation_options(&user).await?;
                let mut key = SoftKey::new();
                let answer = key.create(&opts, &origin);
                auth.add_passkey(&user, &answer, "Software passkey (check)")
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}"))?;
                anyhow::Ok(key)
            })?;
            write(&file, &key, &origin)
        }
        SoftkeyCmd::Sign { file } => {
            let saved: serde_json::Value = serde_json::from_slice(
                &std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?,
            )?;
            let mut key = SoftKey::load(&saved).context("not a saved software passkey")?;
            let origin = saved["origin"].as_str().unwrap_or_default().to_string();
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let options: serde_json::Value =
                serde_json::from_str(&input).context("options: not JSON")?;
            let answer = key.get(&options, &origin);
            write(&file, &key, &origin)?;
            println!("{answer}");
            Ok(())
        }
    }
}

/// `engine admin`.
#[derive(Subcommand)]
pub enum AdminCmd {
    /// Print a one-time, short-lived sign-in link to the control room and
    /// its confirmation code (works while the database is down; needs a
    /// running engine serve). Each use is logged and alerted.
    BreakGlass {
        #[command(flatten)]
        site: crate::SiteArg,
        /// Minutes the link stays valid (1 to 15).
        #[arg(long, default_value_t = 5)]
        minutes: u64,
    },
}

fn canonical(site: &Path) -> Result<PathBuf> {
    site.canonicalize()
        .map_err(|e| anyhow::anyhow!("site folder {}: {e}", site.display()))
}

fn lever_of(cmd: &LeverCmd) -> Result<Option<Lever>> {
    let f = |pairs: &[(&str, &str)]| {
        let v: Vec<(String, String)> = pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        Lever::from_fields(move |k| v.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone()))
            .map_err(anyhow::Error::msg)
    };
    Ok(Some(match cmd {
        LeverCmd::Status | LeverCmd::Approve { .. } | LeverCmd::Fault { .. } => return Ok(None),
        #[cfg(all(feature = "fault-injection", feature = "auth", debug_assertions))]
        LeverCmd::Softkey(_) => return Ok(None),
        LeverCmd::SwitchOff {
            compartment,
            reason,
        } => f(&[
            ("lever", "switch-off"),
            ("compartment", compartment),
            ("reason", reason),
        ])?,
        LeverCmd::BringBack { compartment } => {
            f(&[("lever", "bring-back"), ("compartment", compartment)])?
        }
        LeverCmd::Mode { mode } => f(&[("lever", "mode"), ("mode", mode)])?,
        LeverCmd::Shed { level } => f(&[("lever", "shed"), ("level", &level.to_string())])?,
        LeverCmd::Pause { what } => f(&[("lever", "pause"), ("what", what)])?,
        LeverCmd::Resume { what } => f(&[("lever", "resume"), ("what", what)])?,
        LeverCmd::RateLimit { per_second } => f(&[
            ("lever", "rate-limit"),
            ("per_second", &per_second.to_string()),
        ])?,
        LeverCmd::Block { net } => f(&[("lever", "block"), ("net", net)])?,
        LeverCmd::Unblock { net } => f(&[("lever", "unblock"), ("net", net)])?,
        LeverCmd::Challenge { on } => f(&[("lever", "challenge"), ("on", on)])?,
        LeverCmd::Hold { on } => f(&[("lever", "hold"), ("on", on)])?,
        LeverCmd::RevokeAll => Lever::RevokeAll,
        LeverCmd::RotateSecrets => Lever::RotateSecrets,
        LeverCmd::Rollback => Lever::Rollback,
        LeverCmd::PurgeCdn => Lever::PurgeCdn,
    }))
}

/// `engine control [--site S] [--preview] <lever> ...`.
pub fn control_cmd(site: &Path, preview: bool, cmd: LeverCmd) -> Result<()> {
    #[cfg(all(feature = "fault-injection", feature = "auth", debug_assertions))]
    if let LeverCmd::Softkey(cmd) = cmd {
        return softkey_cmd(site, cmd);
    }
    let site = canonical(site)?;
    let lever = lever_of(&cmd)?;
    let op = match (&cmd, &lever) {
        (LeverCmd::Status, _) => Op::Status,
        (LeverCmd::Approve { id }, _) => Op::Approve { id: id.clone() },
        (LeverCmd::Fault { compartment, fault }, _) => Op::Fault {
            compartment: compartment.clone(),
            fault: fault.clone(),
        },
        (_, Some(l)) => Op::Lever {
            lever: l.clone(),
            preview,
        },
        (_, None) => unreachable!("every other command is a lever"),
    };
    match socket::ask(&site, op)? {
        Some(a) => {
            println!("{}", a.message.trim_end());
            if !a.ok {
                bail!("refused");
            }
            Ok(())
        }
        None => offline(&site, &cmd, lever, preview),
    }
}

/// No server runs: the levers with state are saved for its next start.
fn offline(site: &Path, cmd: &LeverCmd, lever: Option<Lever>, preview: bool) -> Result<()> {
    let mut saved = Saved::load(site);
    match (cmd, lever) {
        (LeverCmd::Status, _) => {
            println!("No engine serve is running for {}.", site.display());
            let s = saved.summary();
            if s.is_empty() {
                println!("Levers: all at rest.");
            } else {
                println!("Levers saved for the next start:");
                for l in s {
                    println!("  {l}");
                }
            }
            Ok(())
        }
        (_, Some(l)) if preview => {
            println!(
                "{} (no server is running: it would be saved for the next start)",
                l.describe()
            );
            Ok(())
        }
        (_, Some(l)) => {
            let msg = saved.apply(&l).map_err(anyhow::Error::msg).or_else(|e| {
                if l == Lever::RotateSecrets {
                    key::HostKey::write_new(site)?;
                    Ok("Rotated the host credential.".to_string())
                } else {
                    Err(e)
                }
            })?;
            saved.store(site)?;
            super::spool_from_shell(site, &socket::local_user(), &l, &msg)?;
            println!(
                "{msg} No engine serve is running for this site: it applies when one starts \
                 (and is written to the audit log then)."
            );
            Ok(())
        }
        _ => bail!(
            "no engine serve is running for {} (this needs one)",
            site.display()
        ),
    }
}

/// `engine admin break-glass`.
pub fn admin_cmd(cmd: AdminCmd) -> Result<()> {
    match cmd {
        AdminCmd::BreakGlass { site, minutes } => {
            let site = canonical(&site.site)?;
            if !(1..=key::MAX_MINUTES).contains(&minutes) {
                bail!("--minutes is 1 to {}", key::MAX_MINUTES);
            }
            let k = key::HostKey::load(&site)?;
            let (token, code, nonce) = k.break_glass(minutes);
            let Some(a) = socket::ask(&site, Op::Issued { nonce })? else {
                bail!(
                    "no engine serve is running for {}: a break-glass link signs in to a running \
                     server (`engine control` works without one)",
                    site.display()
                );
            };
            if !a.ok {
                bail!("{}", a.message);
            }
            let base = a.message.trim_end_matches('/');
            eprintln!(
                "This use is logged and alerted. The link works once, for {minutes} minute(s)."
            );
            println!("{base}/admin/control/break-glass/?token={token}");
            println!("Confirmation code (asked before each dangerous lever): {code}");
            Ok(())
        }
    }
}
