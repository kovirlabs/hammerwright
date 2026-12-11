//! `engine door`: the black-hole door from the host shell (break-glass
//! enrolment, the device list, revocation). DECISIONS.md, "Separate admin
//! origin and the black-hole door".

use anyhow::{Result, bail};
use clap::Subcommand;

use crate::SiteArg;
use crate::db::connect;
use crate::user::auth_for;

#[derive(Subcommand)]
pub enum DoorCmd {
    /// Print a one-time enrolment link (valid 15 minutes): opened on the
    /// admin origin, it lets that browser through the door. A passkey is
    /// still needed to sign in. Break-glass: shown here only.
    Enrol {
        #[command(flatten)]
        site: SiteArg,
    },
    /// The enrolled devices.
    List {
        #[command(flatten)]
        site: SiteArg,
    },
    /// Revoke one device (its id from `engine door list`).
    Revoke {
        #[command(flatten)]
        site: SiteArg,
        id: String,
    },
}

pub fn door_cmd(cmd: DoorCmd) -> Result<()> {
    let site = match &cmd {
        DoorCmd::Enrol { site } | DoorCmd::List { site } | DoorCmd::Revoke { site, .. } => {
            site.site.clone()
        }
    };
    let conn = connect(&site)?;
    conn.ensure_migrated()?;
    let auth = auth_for(&site, conn.db.clone())?;
    if !auth.door_needs_proof() {
        bail!("this site has no black-hole door: set [auth] admin_url (and keep door = true)");
    }
    let rt = &conn.rt;
    match cmd {
        DoorCmd::Enrol { .. } => {
            let link =
                rt.block_on(auth.door_link("/admin/", engine_auth::door::Via::BreakGlass, None))?;
            engine_core::log::info("door: break-glass enrolment link made in the host shell");
            // Logged and alerted (spec: break-glass access).
            rt.block_on(auth.raise_alert(engine_auth::alerts::Raise {
                kind: engine_auth::alerts::kind::BREAK_GLASS,
                severity: engine_auth::alerts::Severity::Critical,
                subject: "A break-glass door enrolment link was made in the host shell".into(),
                detail: serde_json::json!({ "what": "door_enrol" }),
                key: String::new(),
            }));
            println!("One-time enrolment link (valid 15 minutes, this browser only):");
            println!("  {link}");
        }
        DoorCmd::List { .. } => {
            let devices = rt.block_on(auth.door_devices())?;
            if devices.is_empty() {
                println!("No enrolled devices.");
            }
            for d in devices {
                println!(
                    "{}  {}  {}  {}{}",
                    d.id,
                    d.created_at.unix(),
                    d.via,
                    d.label,
                    if d.revoked_at.is_some() {
                        "  (revoked)"
                    } else {
                        ""
                    }
                );
            }
        }
        DoorCmd::Revoke { id, .. } => {
            if rt.block_on(auth.door_revoke(&id, None))? {
                println!("Revoked {id}. Other engine processes stop accepting it within a minute.");
            } else {
                bail!("no live device {id}");
            }
        }
    }
    Ok(())
}
