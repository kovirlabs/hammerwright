//! The control room's own store (D010): operators and their passkeys,
//! one-time setup links, WireGuard peers and the audit log, in the room's
//! own state folder. No site's database is involved, so the room signs
//! operators in and keeps its log while every site (and every site's
//! PostgreSQL) is down.
//!
//! - `state.json` (0600): operators, passkeys, setup links, peers. Small
//!   and rarely written, so it is replaced whole (written beside, synced,
//!   renamed): a crash leaves the old file or the new one, never half.
//! - `audit.jsonl` (0600): one JSON object per line, appended and synced
//!   before the action is answered.
//! - `.engine/control.key`: the host credential (break-glass links), the
//!   same format and checks as a site's (`control::key`).
//! - `wg.key` (0600): the door's WireGuard private key.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

use crate::control::key::{self, now_unix, random_hex};

/// How long a setup link from `engine control-room operator add` works.
pub const SETUP_SECS: u64 = 3600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Passkey {
    /// The credential id (base64url).
    pub id: String,
    /// The COSE public key (base64url).
    pub public_key: String,
    pub count: u32,
    pub added: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Operator {
    pub id: String,
    pub name: String,
    /// The WebAuthn user handle (base64url, 16 random bytes).
    pub handle: String,
    #[serde(default)]
    pub passkeys: Vec<Passkey>,
    pub added: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Setup {
    /// SHA-256 of the token: the file never holds a usable link.
    pub hash: String,
    pub operator: String,
    pub expires: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Peer {
    pub name: String,
    pub public_key: String,
    /// The peer's address on the door's network (`10.77.0.2`).
    pub address: String,
    pub added: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Data {
    #[serde(default)]
    pub operators: Vec<Operator>,
    #[serde(default)]
    pub setups: Vec<Setup>,
    #[serde(default)]
    pub peers: Vec<Peer>,
}

impl Data {
    pub fn operator(&self, id: &str) -> Option<&Operator> {
        self.operators.iter().find(|o| o.id == id)
    }

    /// The operator holding passkey `cred` (base64url id).
    pub fn by_passkey(&self, cred: &str) -> Option<(&Operator, &Passkey)> {
        self.operators.iter().find_map(|o| {
            o.passkeys
                .iter()
                .find(|p| key::same(&p.id, cred))
                .map(|p| (o, p))
        })
    }
}

pub struct Store {
    pub dir: PathBuf,
    data: Mutex<Data>,
    audit: Mutex<()>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").field("dir", &self.dir).finish()
    }
}

/// Create the state folder (0700) if missing; refuse one others can enter.
pub fn state_dir(dir: &Path) -> Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(dir)?.permissions().mode();
    if mode & 0o077 != 0 {
        bail!(
            "{} can be opened by other users (mode {:o}); the control room's state must be 0700",
            dir.display(),
            mode & 0o777
        );
    }
    Ok(())
}

impl Store {
    pub fn open(dir: &Path) -> Result<Store> {
        state_dir(dir)?;
        let p = dir.join("state.json");
        let data = match std::fs::read_to_string(&p) {
            Ok(t) => {
                serde_json::from_str(&t).with_context(|| format!("reading {}", p.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
        };
        Ok(Store {
            dir: dir.to_path_buf(),
            data: Mutex::new(data),
            audit: Mutex::new(()),
        })
    }

    /// Read the data.
    pub fn read<T>(&self, f: impl FnOnce(&Data) -> T) -> T {
        f(&self.data.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Change the data and save it before returning; on a failed save the
    /// change is undone in memory too.
    pub fn write<T>(&self, f: impl FnOnce(&mut Data) -> Result<T>) -> Result<T> {
        let mut d = self.data.lock().unwrap_or_else(|p| p.into_inner());
        let before = d.clone();
        let out = f(&mut d)?;
        if let Err(e) = self.save(&d) {
            *d = before;
            return Err(e);
        }
        Ok(out)
    }

    fn save(&self, d: &Data) -> Result<()> {
        let p = self.dir.join("state.json");
        let tmp = self.dir.join("state.json.new");
        let mut f = key::owner_only(&tmp, false)?;
        f.write_all(&serde_json::to_vec_pretty(d)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &p).with_context(|| format!("replacing {}", p.display()))?;
        if let Ok(d) = std::fs::File::open(&self.dir) {
            let _ = d.sync_all();
        }
        Ok(())
    }

    /// Add an operator with no passkey yet; returns (id, setup token).
    pub fn add_operator(&self, name: &str) -> Result<(String, String)> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
            bail!("an operator's name is 1 to 64 printable characters");
        }
        self.write(|d| {
            if d.operators.iter().any(|o| o.name == name) {
                bail!("there is already an operator named {name:?}");
            }
            let id = random_hex(8);
            let mut h = [0u8; 16];
            getrandom::getrandom(&mut h).map_err(|e| anyhow::anyhow!("random: {e}"))?;
            d.operators.push(Operator {
                id: id.clone(),
                name: name.to_string(),
                handle: engine_auth::webauthn::b64(&h),
                passkeys: Vec::new(),
                added: now_unix(),
            });
            let token = new_setup(d, &id);
            Ok((id, token))
        })
    }

    /// A fresh setup link for an existing operator (another passkey, or a
    /// lost one replaced from a host shell).
    pub fn setup_for(&self, name: &str) -> Result<String> {
        self.write(|d| {
            let id = d
                .operators
                .iter()
                .find(|o| o.name == name)
                .map(|o| o.id.clone())
                .with_context(|| format!("no operator named {name:?}"))?;
            Ok(new_setup(d, &id))
        })
    }

    /// The operator a setup token is for (still valid, not used).
    pub fn setup_operator(&self, token: &str) -> Option<Operator> {
        let h = hash(token);
        let now = now_unix();
        self.read(|d| {
            let s = d
                .setups
                .iter()
                .find(|s| key::same(&s.hash, &h) && s.expires > now)?;
            d.operator(&s.operator).cloned()
        })
    }

    /// Register a passkey through a setup token (the token is used up).
    pub fn finish_setup(&self, token: &str, pk: Passkey) -> Result<Operator> {
        let h = hash(token);
        let now = now_unix();
        self.write(|d| {
            let i = d
                .setups
                .iter()
                .position(|s| key::same(&s.hash, &h) && s.expires > now)
                .context("this setup link has expired or was already used")?;
            let s = d.setups.remove(i);
            if d.by_passkey(&pk.id).is_some() {
                bail!("this passkey is already registered");
            }
            let o = d
                .operators
                .iter_mut()
                .find(|o| o.id == s.operator)
                .context("the operator was removed")?;
            o.passkeys.push(pk);
            Ok(o.clone())
        })
    }

    pub fn set_count(&self, cred: &str, count: u32) -> Result<()> {
        self.write(|d| {
            for o in &mut d.operators {
                for p in &mut o.passkeys {
                    if p.id == cred {
                        p.count = count;
                    }
                }
            }
            Ok(())
        })
    }

    /// Append one entry to the audit log and sync it.
    pub fn audit(&self, actor: &str, action: &str, detail: &str) -> Result<()> {
        let _g = self.audit.lock().unwrap_or_else(|p| p.into_inner());
        let p = self.dir.join("audit.jsonl");
        let mut f = key::owner_only(&p, true)?;
        let mut line = serde_json::to_vec(&serde_json::json!({
            "at": now_unix(),
            "actor": actor,
            "action": action,
            "detail": detail,
        }))?;
        line.push(b'\n');
        f.write_all(&line)?;
        f.sync_data()?;
        Ok(())
    }

    /// Audit, and on failure say so in the log (an action is never
    /// undone because its entry could not be written; the alert is loud).
    pub fn audit_or_alert(&self, actor: &str, action: &str, detail: &str) {
        if let Err(e) = self.audit(actor, action, detail) {
            crate::control::alert(&format!("audit log not written ({action}): {e:#}"));
        }
    }

    /// Break-glass nonces already used (survives restarts).
    pub fn used_nonces(&self) -> HashMap<String, u64> {
        let p = self.dir.join(".engine/break-glass-used");
        let now = now_unix();
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (n, e) = l.split_once(' ')?;
                let e = e.parse().ok()?;
                (e > now).then(|| (n.to_string(), e))
            })
            .collect()
    }

    pub fn use_nonce(&self, nonce: &str, expires: u64) -> Result<()> {
        key::engine_dir(&self.dir)?;
        let mut f = key::owner_only(&self.dir.join(".engine/break-glass-used"), true)?;
        writeln!(f, "{nonce} {expires}")?;
        f.sync_data()?;
        Ok(())
    }
}

fn new_setup(d: &mut Data, operator: &str) -> String {
    let now = now_unix();
    d.setups.retain(|s| s.expires > now);
    let token = random_hex(24);
    d.setups.push(Setup {
        hash: hash(&token),
        operator: operator.to_string(),
        expires: now + SETUP_SECS,
    });
    token
}

pub fn hash(token: &str) -> String {
    use sha2::Digest as _;
    key::hex(&sha2::Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operators_setups_and_the_audit_log_survive_a_reopen() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("room");
        let s = Store::open(&dir).unwrap();
        let (id, token) = s.add_operator("ana").unwrap();
        assert!(s.add_operator("ana").is_err(), "names are unique");
        assert_eq!(s.setup_operator(&token).unwrap().id, id);
        let pk = Passkey {
            id: "AAAA".into(),
            public_key: "BBBB".into(),
            count: 0,
            added: 1,
        };
        s.finish_setup(&token, pk.clone()).unwrap();
        assert!(
            s.finish_setup(&token, pk).is_err(),
            "a setup link works once"
        );
        s.audit("ana", "sign-in", "passkey").unwrap();
        s.audit("ana", "lever", "mode files-only").unwrap();
        drop(s);

        let s = Store::open(&dir).unwrap();
        assert_eq!(
            s.read(|d| d.by_passkey("AAAA").unwrap().0.name.clone()),
            "ana"
        );
        let log = std::fs::read_to_string(dir.join("audit.jsonl")).unwrap();
        assert_eq!(log.lines().count(), 2);
        use std::os::unix::fs::PermissionsExt as _;
        for f in ["audit.jsonl", "state.json"] {
            let m = std::fs::metadata(dir.join(f)).unwrap().permissions().mode();
            assert_eq!(m & 0o077, 0, "{f} is the owner's only");
        }
        assert!(
            !std::fs::read_to_string(dir.join("state.json"))
                .unwrap()
                .contains(&token),
            "the file keeps a hash, never the link"
        );
    }

    #[test]
    fn a_state_folder_others_can_enter_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("room");
        std::fs::create_dir(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Store::open(&dir).is_err());
    }
}
