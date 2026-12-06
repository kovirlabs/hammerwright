//! The control socket: `engine control` and `engine admin break-glass`
//! talk to the running server here (DECISIONS.md, "The control room").
//!
//! A Unix socket, not a file the server watches: an answer comes back at
//! once (the result of the lever, or why it was refused), nothing is
//! polled, and the kernel tells the server who is calling. Three checks:
//! the socket file is 0600 in the 0700 `.engine/` folder, the caller's
//! user id (`SO_PEERCRED`) must be the owner of the host credential (or
//! root: the control room's host process, D010, reads every site's
//! readings and pulls its levers here), and every request carries that
//! credential. Nothing here needs the database.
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
    /// The local user (`$USER`), for the audit log.
    pub who: String,
    #[serde(flatten)]
    pub op: Op,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Op {
    Status,
    Lever {
        lever: Lever,
        #[serde(default)]
        preview: bool,
    },
    Approve {
        id: String,
    },
    /// A break-glass link was issued.
    Issued {
        nonce: String,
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
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
    }
    let owner = {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(key::key_path(&c.site))?.uid()
    };
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = l.accept().await else {
                continue;
            };
            let c = c.clone();
            tokio::spawn(async move {
                if let Err(e) = one(c, stream, owner).await {
                    eprintln!("control socket: {e:#}");
                }
            });
        }
    });
    Ok(p)
}

async fn one(c: Arc<ControlRoom>, stream: tokio::net::UnixStream, owner: u32) -> Result<()> {
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};
    let uid = stream.peer_cred().map(|p| p.uid()).ok();
    let (r, mut w) = stream.into_split();
    let mut line = String::new();
    tokio::io::BufReader::new(r.take(64 * 1024))
        .read_line(&mut line)
        .await?;
    let a = if uid != Some(owner) && uid != Some(0) {
        answer(Err("refused: not the site's owner".into()))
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
    let op = Operator {
        name: format!("{} (shell)", ask.who),
        user_id: None,
        break_glass: None,
    };
    let by = By {
        op,
        session: None,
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
        Op::Issued { nonce } => {
            c.note_issued(&nonce, &ask.who).await;
            let base = match *c.control_addr.lock().unwrap_or_else(|p| p.into_inner()) {
                Some(a) => format!("http://{a}"),
                None => c.public_url.trim_end_matches('/').to_string(),
            };
            Answer {
                ok: true,
                message: base,
                data: Json::Null,
            }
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
    ask_within(site, op, &local_user(), std::time::Duration::from_secs(60))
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
