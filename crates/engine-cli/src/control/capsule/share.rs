//! Content shared between sites (D055), the room's part: it holds each
//! cell's signing key (D017) and is the only thing that moves a bundle.
//!
//! Every [`EVERY`] it makes a round of the sites that have an
//! organisation, each on its own control socket: it asks what the site
//! offers, takes a new bundle from a library into its spool, signs the
//! envelope with that cell's key, tells every site its organisation's
//! libraries, and hands each subscriber the bundles it wants. A site never
//! opens another's files, socket or database, and the room never opens a
//! path a site could have changed: bytes only cross the sockets.
//!
//! In the room's state folder (0700):
//!
//! - `cells/<site>.json` (0600): the site's cell id and its Ed25519 key,
//!   made on first use. A site is held to its first cell id, and a cell to
//!   one site, so a site cannot have bundles signed as another's.
//! - `share/<site>/`: the spool of one library, `<seq>.zip` and
//!   `envelope.json` (the last bundle only).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use engine_admin::environments::Limits;
use engine_admin::sharing::{Announce, Library, SiteShare, Want};
use engine_auth::webauthn::{b64, unb64};
use engine_db::records::CellId;
use engine_db::share_format::ShareEnvelope;
use engine_db::sync_format::CellSigner;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::Room;
use super::sites::SiteEntry;
use super::store::{Store, state_dir};
use crate::control::key;
use crate::control::socket::{self, Answer, Op};

/// How often the room makes a round.
pub const EVERY: Duration = Duration::from_secs(60);
/// How long one site may take for one step: a library may make its bundle
/// again, a subscriber imports a whole one.
const WAIT: Duration = Duration::from_secs(300);
/// Who the room is in a site's log.
const WHO: &str = "sharing";

// ----- cell keys -------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct CellFile {
    cell: String,
    /// The key pair, PKCS #8 (base64url).
    pkcs8: String,
}

/// A cell's signing key, as the room holds it.
struct CellKey {
    cell: CellId,
    pair: Ed25519KeyPair,
}

impl CellSigner for CellKey {
    fn cell(&self) -> CellId {
        self.cell
    }
    fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.pair.sign(message).as_ref().to_vec()
    }
}

impl CellKey {
    fn public(&self) -> String {
        key::hex(self.pair.public_key().as_ref())
    }
}

fn cells_dir(state: &Path) -> PathBuf {
    state.join("cells")
}

fn cell_path(state: &Path, site: &str) -> PathBuf {
    cells_dir(state).join(format!("{site}.json"))
}

fn read_cell(p: &Path) -> Result<Option<CellFile>> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some(
            serde_json::from_slice(&b).with_context(|| format!("reading {}", p.display()))?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
    }
}

/// The key of the cell `site` says it is, made the first time.
fn cell_key(store: &Store, site: &str, cell: &str) -> Result<CellKey> {
    let id = CellId::parse(cell).context("the site's cell id is not a UUID")?;
    let cell = id.to_string();
    let state = &store.dir;
    state_dir(&cells_dir(state))?;
    let p = cell_path(state, site);
    let f = match read_cell(&p)? {
        Some(f) if f.cell == cell => f,
        Some(f) => bail!(
            "it says it is cell {cell}, but it was cell {}: if its database was replaced on \
             purpose, run `engine control-room site forget-cell {site}`",
            f.cell
        ),
        None => {
            for e in std::fs::read_dir(cells_dir(state))? {
                let other = e?.path();
                if other.extension().is_some_and(|x| x == "json")
                    && read_cell(&other)?.is_some_and(|f| f.cell == cell)
                {
                    bail!(
                        "it says it is cell {cell}, which belongs to the site {}",
                        other.file_stem().unwrap_or_default().to_string_lossy()
                    );
                }
            }
            let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
                .map_err(|_| anyhow::anyhow!("no randomness for a cell key"))?;
            let f = CellFile {
                cell,
                pkcs8: b64(doc.as_ref()),
            };
            replace(&p, &serde_json::to_vec(&f)?)?;
            store.audit(WHO, "cell key made", site)?;
            f
        }
    };
    let der = unb64(&f.pkcs8).with_context(|| format!("{}: the key", p.display()))?;
    let pair = Ed25519KeyPair::from_pkcs8(&der)
        .map_err(|_| anyhow::anyhow!("{}: not an Ed25519 key", p.display()))?;
    Ok(CellKey { cell: id, pair })
}

/// Drop a site's cell and key, and what is spooled under it.
pub fn forget_cell(state: &Path, site: &str) -> Result<()> {
    if !super::sites::name_ok(site) {
        bail!("no site named {site}");
    }
    let _one = lock(state)?;
    match std::fs::remove_file(cell_path(state, site)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("{site} has no cell key here")
        }
        r => r?,
    }
    unspool(state, site)
}

/// Write `p` (0600) whole: beside, synced, renamed.
fn replace(p: &Path, body: &[u8]) -> Result<()> {
    let tmp = p.with_extension("new");
    let mut f = key::owner_only(&tmp, false)?;
    f.write_all(body)?;
    f.sync_all()?;
    std::fs::rename(&tmp, p).with_context(|| format!("replacing {}", p.display()))
}

// ----- the spool -------------------------------------------------------------

fn spool(state: &Path, site: &str) -> PathBuf {
    state.join("share").join(site)
}

fn spooled(state: &Path, site: &str) -> Option<ShareEnvelope> {
    let b = std::fs::read(spool(state, site).join("envelope.json")).ok()?;
    serde_json::from_slice(&b).ok()
}

fn unspool(state: &Path, site: &str) -> Result<()> {
    match std::fs::remove_dir_all(spool(state, site)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// One round at a time, the running room's or a shell's.
fn lock(state: &Path) -> Result<std::fs::File> {
    state_dir(&state.join("share"))?;
    let f = key::owner_only(&state.join("share/lock"), true)?;
    f.lock()?;
    Ok(f)
}

/// A hash of what passes through on its way to a file.
struct Hashed<W> {
    to: W,
    hash: Sha256,
}

impl<W: std::io::Write> std::io::Write for Hashed<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.to.write(b)?;
        self.hash.update(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.to.flush()
    }
}

/// Take the bundle `sha256` from a library, sign it and keep it.
fn take(
    store: &Store,
    s: &SiteEntry,
    organisation: &str,
    sha256: &str,
    key: &CellKey,
) -> Result<ShareEnvelope> {
    let dir = spool(&store.dir, &s.name);
    state_dir(&dir)?;
    // Seconds since 1970 at least, so a spool lost with the state folder
    // does not start the sequence again below what subscribers have.
    let last = spooled(&store.dir, &s.name).map_or(0, |e| e.seq);
    let seq = (last + 1).max(key::now_unix() as i64);
    let zip = dir.join(format!("{seq}.zip"));
    let mut to = Hashed {
        to: key::owner_only(&zip, false)?,
        hash: Sha256::new(),
    };
    let max = Limits::for_machine().max_bytes as u64;
    let got = socket::fetch_bundle(&s.path, sha256, max, WHO, WAIT, &mut to);
    let bytes = match got {
        Ok(Ok(n)) if key::hex(&to.hash.finalize()) == sha256 => n,
        bad => {
            let _ = std::fs::remove_file(&zip);
            match bad {
                Ok(Ok(_)) => bail!("its bundle does not match the hash it gave"),
                Ok(Err(why)) => bail!("its bundle: {why}"),
                Err(e) => return Err(e.context("its bundle")),
            }
        }
    };
    to.to.sync_all()?;
    let e = ShareEnvelope::seal(organisation, seq, sha256, bytes, key);
    replace(&dir.join("envelope.json"), &serde_json::to_vec(&e)?)?;
    for f in std::fs::read_dir(&dir)?.flatten() {
        let p = f.path();
        if p.extension().is_some_and(|x| x == "zip") && p != zip {
            let _ = std::fs::remove_file(p);
        }
    }
    store.audit(
        WHO,
        "share bundle signed",
        &format!("{} {seq} ({organisation})", s.name),
    )?;
    Ok(e)
}

// ----- the round -------------------------------------------------------------

/// Ask one site; `None` when it does not run or its database sleeps.
fn ask(s: &SiteEntry, op: Op) -> Result<Option<Answer>> {
    match socket::ask_within(&s.path, op, WHO, WAIT)? {
        None => Ok(None),
        Some(a) if !a.ok => bail!(a.message),
        Some(a) if a.data["asleep"].as_bool() == Some(true) => Ok(None),
        Some(a) => Ok(Some(a)),
    }
}

/// One round over `sites`: what happened, a line each. A site that fails
/// is a line and does not stop the others.
pub fn round(store: &Store, sites: &[SiteEntry]) -> Result<Vec<String>> {
    // A site that left its organisation is still told so.
    let known = |s: &SiteEntry| cell_path(&store.dir, &s.name).exists();
    if !sites.iter().any(|s| s.organisation.is_some() || known(s)) {
        return Ok(Vec::new());
    }
    let _one = lock(&store.dir)?;
    let mut out = Vec::new();
    let mut libraries: Vec<(&SiteEntry, String, Library, ShareEnvelope)> = Vec::new();
    let mut keys: Vec<(&str, String)> = Vec::new();
    for s in sites {
        let Some(org) = s.organisation.as_deref() else {
            unspool(&store.dir, &s.name)?;
            continue;
        };
        match offer(store, s, org, &mut out) {
            Ok(Some((public, e))) => {
                keys.push((&s.name, public.clone()));
                if let Some(e) = e {
                    let l = Library {
                        cell: e.library.clone(),
                        name: s.name.clone(),
                        public_key: public,
                    };
                    libraries.push((s, org.to_string(), l, e));
                }
            }
            Ok(None) => {}
            Err(e) => out.push(format!("{}: {e:#}", s.name)),
        }
    }
    for s in sites {
        if s.organisation.is_none() && !known(s) {
            continue;
        }
        // Only its own organisation's libraries, and never itself.
        let theirs: Vec<_> = libraries
            .iter()
            .filter(|(l, org, ..)| Some(org) == s.organisation.as_ref() && l.name != s.name)
            .collect();
        let announce = Announce {
            organisation: s.organisation.clone(),
            public_key: keys
                .iter()
                .find(|(n, _)| *n == s.name)
                .map(|(_, k)| k.clone()),
            libraries: theirs.iter().map(|(_, _, l, _)| l.clone()).collect(),
        };
        let wants: Vec<Want> = match ask(s, Op::ShareAnnounce { announce }) {
            Ok(Some(a)) => match serde_json::from_value(a.data) {
                Ok(w) => w,
                Err(e) => {
                    out.push(format!("{}: its answer: {e}", s.name));
                    continue;
                }
            },
            Ok(None) => continue,
            Err(e) => {
                out.push(format!("{}: {e:#}", s.name));
                continue;
            }
        };
        for (l, _, lib, e) in theirs {
            if !wants.iter().any(|w| w.library == lib.cell && w.seq < e.seq) {
                continue;
            }
            let line = match deliver(store, l, s, e) {
                Ok(m) => format!("{} to {}: {m}", l.name, s.name),
                Err(e) => format!("{} to {}: {e:#}", l.name, s.name),
            };
            store.audit_or_alert(WHO, "share bundle delivered", &line);
            out.push(line);
        }
    }
    Ok(out)
}

/// A site's public key and, for a library, its current signed bundle.
/// `None`: it does not run.
fn offer(
    store: &Store,
    s: &SiteEntry,
    org: &str,
    out: &mut Vec<String>,
) -> Result<Option<(String, Option<ShareEnvelope>)>> {
    let kept = spooled(&store.dir, &s.name).filter(|e| e.organisation == org);
    let Some(a) = ask(s, Op::ShareStatus)? else {
        // Stopped or asleep: what it offered last still stands.
        return match (read_cell(&cell_path(&store.dir, &s.name))?, kept) {
            (Some(f), Some(e)) if f.cell == e.library => {
                let k = cell_key(store, &s.name, &f.cell)?;
                Ok(Some((k.public(), Some(e))))
            }
            _ => Ok(None),
        };
    };
    let now: SiteShare = serde_json::from_value(a.data).context("its answer")?;
    let k = cell_key(store, &s.name, &now.cell)?;
    let public = k.public();
    let Some(ready) = now.ready.filter(|_| now.offering) else {
        unspool(&store.dir, &s.name)?;
        return Ok(Some((public, None)));
    };
    let e = match kept {
        Some(e) if e.sha256 == ready.sha256 && e.library == now.cell => e,
        _ => {
            let e = take(store, s, org, &ready.sha256, &k)?;
            out.push(format!("{}: signed bundle {}", s.name, e.seq));
            e
        }
    };
    Ok(Some((public, Some(e))))
}

fn deliver(store: &Store, from: &SiteEntry, to: &SiteEntry, e: &ShareEnvelope) -> Result<String> {
    let zip = spool(&store.dir, &from.name).join(format!("{}.zip", e.seq));
    let mut f = std::fs::File::open(&zip).with_context(|| format!("{}", zip.display()))?;
    match socket::deliver(&to.path, e.clone(), &mut f, WHO, WAIT)? {
        None => bail!("the site is not running"),
        Some(a) if a.ok => Ok(a.message),
        Some(a) => bail!(a.message),
    }
}

/// The running room's rounds, off its one thread.
pub fn spawn(room: Arc<Room>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last = Vec::new();
        loop {
            tick.tick().await;
            let r = room.clone();
            let done = tokio::task::spawn_blocking(move || round(&r.store, &r.sites())).await;
            let lines = match done {
                Ok(Ok(l)) => l,
                Ok(Err(e)) => vec![format!("{e:#}")],
                Err(e) => vec![e.to_string()],
            };
            // The same trouble every minute is said once.
            for l in lines.iter().filter(|l| !last.contains(*l)) {
                eprintln!("control room: sharing: {l}");
            }
            last = lines;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each site keeps its first cell, and a cell its first site; the key
    /// stays the same and in a file of the room's alone.
    #[test]
    fn a_cell_belongs_to_one_site() {
        use std::os::unix::fs::PermissionsExt as _;
        let t = tempfile::tempdir().unwrap();
        let s = Store::open(&t.path().join("room")).unwrap();
        let (one, two) = (CellId([1; 16]).to_string(), CellId([2; 16]).to_string());
        let k = cell_key(&s, "blog", &one).unwrap().public();
        assert_eq!(cell_key(&s, "blog", &one).unwrap().public(), k);
        let e = cell_key(&s, "shop", &one).err().unwrap().to_string();
        assert!(e.contains("belongs to the site blog"), "{e}");
        let e = cell_key(&s, "blog", &two).err().unwrap().to_string();
        assert!(e.contains("but it was cell"), "{e}");
        let mode = std::fs::metadata(cell_path(&s.dir, "blog"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        // Forgotten, the site may be another cell, with another key.
        forget_cell(&s.dir, "blog").unwrap();
        assert_ne!(cell_key(&s, "blog", &two).unwrap().public(), k);
        assert!(forget_cell(&s.dir, "../x").is_err());
    }
}
