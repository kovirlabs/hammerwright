//! The control socket: `engine control` (break-glass from a host shell)
//! and the control-room capsule (its panel, previews and levers) talk to
//! the running server here (DECISIONS.md, "The control room as a host
//! process (D010)").
//!
//! A Unix socket, not a file the server watches: an answer comes back at
//! once (the result of the lever, or why it was refused), nothing is
//! polled, and the kernel tells the server who is calling. Three checks:
//! the socket file is 0660 (the site's group) in the 0750 `.engine/`
//! folder; the caller (`SO_PEERCRED`) must be the owner of the host
//! credential, or run with the `hammerwright-control` group, the control
//! room's host process (D010, D022), which is a member of every site's
//! group and so can reach the socket and read the key; and every request
//! carries that credential. Root is not admitted. Nothing here needs the
//! database.
//!
//! One JSON object per line each way.

use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::levers::Lever;
use super::{By, ControlRoom, Operator, key};

/// Where the server listens for `engine control`: `.engine/control.sock`,
/// or, when that path is too long for a Unix socket, a name made from it
/// in `$XDG_RUNTIME_DIR`.
pub fn path(site: &Path) -> PathBuf {
    let p = site.join(".engine/control.sock");
    if p.as_os_str().len() < 100 {
        return p;
    }
    use sha2::Digest as _;
    let h = key::hex(&sha2::Sha256::digest(site.as_os_str().as_encoded_bytes()));
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| site.join(".engine"));
    dir.join(format!("hammerwright-control-{}.sock", &h[..16]))
}

/// A request.
#[derive(Debug, Serialize, Deserialize)]
pub struct Ask {
    pub key: String,
    /// The local user (`$USER`), or the room's operator, for the audit log.
    pub who: String,
    /// Through what: `shell` (default) or `control room`.
    #[serde(default)]
    pub via: Option<String>,
    #[serde(flatten)]
    pub op: Op,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Op {
    Status,
    /// Everything the room's page for this site shows ([`super::view::Panel`]).
    Panel,
    Lever {
        lever: Lever,
        #[serde(default)]
        preview: bool,
    },
    Approve {
        id: String,
    },
    /// Turn a feature flag on or off.
    Flag {
        name: String,
        on: bool,
    },
    /// The fault-injection suite (debug builds with `fault-injection`).
    Fault {
        compartment: String,
        fault: String,
    },
}

/// An answer.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Answer {
    pub ok: bool,
    pub message: String,
    #[serde(default)]
    pub data: Json,
}

fn answer(r: Result<String, String>) -> Answer {
    match r {
        Ok(m) => Answer {
            ok: true,
            message: m,
            data: Json::Null,
        },
        Err(m) => Answer {
            ok: false,
            message: m,
            data: Json::Null,
        },
    }
}

/// Listen on the site's control socket (on the control room's runtime).
pub fn serve(c: Arc<ControlRoom>) -> Result<PathBuf> {
    let p = path(&c.site);
    key::engine_dir(&c.site)?;
    if p.exists() {
        // A server still running answers; a stale file from a crash does not.
        if std::os::unix::net::UnixStream::connect(&p).is_ok() {
            bail!(
                "another engine serve answers on {} (one server per site folder)",
                p.display()
            );
        }
        std::fs::remove_file(&p).with_context(|| format!("removing {}", p.display()))?;
    }
    let l =
        tokio::net::UnixListener::bind(&p).with_context(|| format!("binding {}", p.display()))?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o660))?;
    }
    key::share_with_group(&c.site)?;
    let owner = {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(key::key_path(&c.site))?.uid()
    };
    // Looked up once: the room's group is made by its installer, and a
    // site started before it exists admits its owner alone until restarted.
    let control = super::capsule::privilege::group_id(super::capsule::privilege::USER);
    let peers = Peers { owner, control };
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = l.accept().await else {
                continue;
            };
            let c = c.clone();
            tokio::spawn(async move {
                if let Err(e) = one(c, stream, peers).await {
                    eprintln!("control socket: {e:#}");
                }
            });
        }
    });
    Ok(p)
}

/// Who may talk to a site's socket: the key's owner, and processes whose
/// group is the control room's (D022).
#[derive(Debug, Clone, Copy)]
pub struct Peers {
    pub owner: u32,
    pub control: Option<u32>,
}

impl Peers {
    /// Whether a caller with this user and (effective, primary) group id
    /// is admitted. Root is not: it has no business here since D022.
    pub fn admits(&self, uid: u32, gid: u32) -> bool {
        uid == self.owner || self.control.is_some_and(|g| g == gid && g != 0)
    }
}

async fn one(c: Arc<ControlRoom>, stream: tokio::net::UnixStream, peers: Peers) -> Result<()> {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};
    let cred = stream.peer_cred().ok();
    let (r, mut w) = stream.into_split();
    let mut line = String::new();
    tokio::io::BufReader::new(r.take(64 * 1024))
        .read_line(&mut line)
        .await?;
    let a = if !cred.is_some_and(|p| peers.admits(p.uid(), p.gid())) {
        answer(Err(
            "refused: not the site's owner or the control room".into()
        ))
    } else {
        match serde_json::from_str::<Ask>(&line) {
            Err(e) => answer(Err(format!("bad request: {e}"))),
            Ok(ask) if !c.key().matches(&ask.key) => {
                super::alert("a request on the control socket had a wrong credential");
                answer(Err("refused: wrong credential".into()))
            }
            Ok(ask) => handle(&c, ask).await,
        }
    };
    let mut out = serde_json::to_vec(&a)?;
    out.push(b'\n');
    w.write_all(&out).await?;
    Ok(())
}

async fn handle(c: &ControlRoom, ask: Ask) -> Answer {
    let via = match ask.via.as_deref() {
        Some("control room") => "control room",
        _ => "shell",
    };
    let op = Operator {
        name: format!("{} ({via})", ask.who),
        user_id: None,
    };
    let by = By {
        op,
        request_id: None,
    };
    match ask.op {
        Op::Status => {
            let r = c.readings();
            Answer {
                ok: true,
                message: r.text(),
                data: serde_json::to_value(&r).unwrap_or(Json::Null),
            }
        }
        Op::Lever {
            lever,
            preview: true,
        } => {
            let p = c.preview(&lever, None);
            let mut m = format!("{}\n{}", p.lever, p.effect);
            if let Some(r) = &p.reverse {
                m.push_str(&format!("\nReverse: {r}"));
            }
            for w in &p.warnings {
                m.push_str(&format!("\nWarning: {w}"));
            }
            Answer {
                ok: p.available,
                message: m,
                data: serde_json::to_value(&p).unwrap_or(Json::Null),
            }
        }
        Op::Lever { lever, .. } => answer(c.request(&by, &lever).await),
        Op::Approve { id } => answer(c.approve(&by, &id).await),
        Op::Panel => Answer {
            ok: true,
            message: String::new(),
            data: serde_json::to_value(c.panel()).unwrap_or(Json::Null),
        },
        Op::Flag { name, on } => {
            let actor = by.op.actor();
            answer(
                c.flags
                    .set(&c.db, &actor, &name, on)
                    .await
                    .map(|()| format!("{name} is {}", if on { "on" } else { "off" }))
                    .map_err(|e| format!("{e:#}")),
            )
        }
        Op::Fault { compartment, fault } => answer(fault_op(c, &compartment, &fault)),
    }
}

#[cfg(all(feature = "fault-injection", debug_assertions))]
fn fault_op(c: &ControlRoom, compartment: &str, fault: &str) -> Result<String, String> {
    use engine_core::compartments::Fault;
    let comp = super::levers::compartment_named(compartment)?;
    if fault == "clear" {
        c.reg.clear(comp);
        return Ok(format!("{comp}: fault cleared"));
    }
    let f = Fault::ALL
        .into_iter()
        .find(|f| f.name() == fault)
        .ok_or_else(|| {
            format!(
                "no fault `{fault}` (one of: {}, clear)",
                Fault::ALL.map(|f| f.name()).join(", ")
            )
        })?;
    c.reg.inject(comp, f);
    Ok(format!("{comp}: {} injected", f.name()))
}

#[cfg(not(all(feature = "fault-injection", debug_assertions)))]
fn fault_op(_: &ControlRoom, _: &str, _: &str) -> Result<String, String> {
    Err("this server has no fault injection (a debug build with `fault-injection` only)".into())
}

/// Send one request to the running server of `site`. `Ok(None)`: no
/// server answers there.
pub fn ask(site: &Path, op: Op) -> Result<Option<Answer>> {
    send(
        site,
        op,
        &local_user(),
        None,
        std::time::Duration::from_secs(60),
    )
}

/// [`ask`] for the control room's host process: `who` names the operator
/// in the site's audit log, and a site that does not answer within
/// `wait` (starved, stopped mid-way) is an error, not a hang.
pub fn ask_within(
    site: &Path,
    op: Op,
    who: &str,
    wait: std::time::Duration,
) -> Result<Option<Answer>> {
    send(site, op, who, Some("control room"), wait)
}

fn send(
    site: &Path,
    op: Op,
    who: &str,
    via: Option<&str>,
    wait: std::time::Duration,
) -> Result<Option<Answer>> {
    let p = path(site);
    let mut s = match std::os::unix::net::UnixStream::connect(&p) {
        Ok(s) => s,
        // Another site's (or another user's) socket: not "not running".
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => bail!(
            "{}: permission denied; the control socket is its site user's only",
            p.display()
        ),
        Err(_) => return Ok(None),
    };
    let key = key::HostKey::load(site)?;
    let ask = Ask {
        key: key.text(),
        who: who.to_string(),
        via: via.map(str::to_string),
        op,
    };
    let mut line = serde_json::to_vec(&ask)?;
    line.push(b'\n');
    s.set_read_timeout(Some(wait))?;
    s.set_write_timeout(Some(wait))?;
    s.write_all(&line)?;
    let mut out = String::new();
    std::io::BufReader::new(s).read_line(&mut out)?;
    Ok(Some(
        serde_json::from_str(&out).context("the server's answer on the control socket")?,
    ))
}

/// The local user, for the audit log.
pub fn local_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "unknown".into())
}

#[cfg(test)]
mod peer_tests {
    use super::Peers;

    /// The site's own user and the control room's group are admitted; a
    /// user outside the group, and root, are refused (D022).
    #[test]
    fn the_socket_admits_the_owner_and_the_room_only() {
        let p = Peers {
            owner: 1001,
            control: Some(990),
        };
        assert!(p.admits(1001, 1001));
        assert!(p.admits(989, 990), "the room's user, by its group");
        assert!(!p.admits(1002, 1002), "another site's user");
        assert!(!p.admits(1002, 1001), "a member of the site's group only");
        assert!(!p.admits(0, 0), "root");
        // No room installed: the owner alone.
        let alone = Peers {
            owner: 1001,
            control: None,
        };
        assert!(alone.admits(1001, 1001) && !alone.admits(0, 0));
        // A room group of 0 is never trusted.
        assert!(
            !Peers {
                owner: 1001,
                control: Some(0)
            }
            .admits(0, 0)
        );
    }
}
