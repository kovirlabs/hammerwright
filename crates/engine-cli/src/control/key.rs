//! The host credential (`control.key` in [`state_dir`]) and break-glass links.
//!
//! The credential is 32 random bytes, hex, in a file only the site's owner
//! and the site's group can read (0640, in a 0750 folder: the host's
//! `/var/lib/hammerwright/sites/<site>`, else `.engine/` with a
//! `.gitignore` of `*`): the group is how the control room's host user,
//! `hammerwright-control`, reads it (D022). It never leaves the host:
//! `engine control` sends it over the control socket, and `engine admin
//! break-glass` signs a link with it. Both work while the database is down, because nothing here
//! touches the database.
//!
//! A break-glass token is `bg1.<nonce>.<expiry>.<mac>`: a random nonce, an
//! expiry (seconds since 1970, hex) and HMAC-SHA256 over both. The server
//! takes each nonce once (kept in memory and in
//! `break-glass-used` until it expires, so a restart cannot replay
//! one). With the link, `engine control-room break-glass` prints an eight-digit
//! confirmation code (an HMAC of the nonce) that is never in the link:
//! a break-glass operator types it before each dangerous lever, so a link
//! that leaked through a browser's history alone cannot pull one.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The longest a break-glass link may live.
pub const MAX_MINUTES: u64 = 15;

/// The site's `.engine/` folder, created 0750 (owner, and the site's group
/// may enter it: D022) with a `.gitignore` of `*` so nothing in it is ever
/// committed. Every file in it but the key and the socket stays 0600.
pub fn engine_dir(site: &Path) -> Result<PathBuf> {
    let dir = site.join(".engine");
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o750);
    b.create(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(&ignore, "*\n");
    }
    Ok(dir)
}

/// The folder of the control room's own files (its key, lever state, used
/// break-glass links and waiting audit entries): `<root>/<site folder's
/// name>` when the host made one for this site (the unit's
/// `StateDirectory=`), else `.engine/`. The server and `engine control` in a
/// shell find the same one without any setting. The folder must belong to
/// the site folder's owner, so a site of the same name elsewhere on the
/// machine doesn't use it.
pub fn state_dir(site: &Path) -> PathBuf {
    state_dir_in(&engine_core::host::control_state_root(), site)
}

fn state_dir_in(root: &Path, site: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let found = || {
            let site = site.canonicalize().ok()?;
            let dir = root.join(site.file_name()?);
            let m = std::fs::symlink_metadata(&dir).ok()?;
            (m.is_dir() && m.uid() == std::fs::metadata(&site).ok()?.uid()).then_some(dir)
        };
        if let Some(dir) = found() {
            return dir;
        }
    }
    let _ = root;
    site.join(".engine")
}

/// Move what an earlier version kept in `.engine/` to [`state_dir`] (the
/// server, when it starts). Nothing is lost if it stops half way: the old
/// file goes last.
pub fn adopt_state(site: &Path) -> Result<()> {
    adopt(&site.join(".engine"), &state_dir(site))
}

fn adopt(old: &Path, new: &Path) -> Result<()> {
    if old == new {
        return Ok(());
    }
    for name in [
        "control.key",
        "control.json",
        "break-glass-used",
        "control-audit.jsonl",
        "control-audit.jsonl.replaying",
    ] {
        let (from, to) = (old.join(name), new.join(name));
        let Ok(body) = std::fs::read(&from) else {
            continue;
        };
        // Audit entries are added to those already there; of the rest the
        // newer folder's file is the one in use.
        let audit = name.starts_with("control-audit");
        if audit || !to.exists() {
            let to = if audit {
                new.join("control-audit.jsonl")
            } else {
                to
            };
            let mut f = owner_only(&to, true)?;
            f.write_all(&body)?;
            f.sync_all()?;
        }
        std::fs::remove_file(&from).with_context(|| format!("removing {}", from.display()))?;
    }
    Ok(())
}

/// Create (or truncate) `path` readable by the owner only.
pub fn owner_only(path: &Path, append: bool) -> Result<std::fs::File> {
    open_mode(path, append, 0o600)
}

fn open_mode(path: &Path, append: bool, mode: u32) -> Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true);
    if append {
        o.append(true);
    } else {
        o.write(true).truncate(true);
    }
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, mode);
    let f = o
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    Ok(f)
}

/// The host credential.
#[derive(Clone)]
pub struct HostKey([u8; 32]);

impl std::fmt::Debug for HostKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HostKey(..)")
    }
}

pub fn key_path(site: &Path) -> PathBuf {
    state_dir(site).join("control.key")
}

/// Open an existing site's `.engine/` folder and the key's folder
/// ([`state_dir`], D033) (0750) and the key (0640) to the site's group, for
/// sites made before D022 (0700 and 0600). Run by the site's own server
/// when it starts; never widens anything to others.
#[cfg(unix)]
pub fn share_with_group(site: &Path) -> Result<()> {
    share(&site.join(".engine"), &key_path(site))
}

#[cfg(unix)]
fn share(engine: &Path, key: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let folder = key.parent().unwrap_or(engine);
    for (p, want) in [(engine, 0o750), (folder, 0o750), (key, 0o640)] {
        let m = std::fs::metadata(p)
            .with_context(|| format!("{}", p.display()))?
            .permissions()
            .mode();
        if m & 0o777 != want && m & 0o027 == 0 {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(want))
                .with_context(|| format!("chmod {want:o} {}", p.display()))?;
        }
    }
    Ok(())
}

fn random32() -> Result<[u8; 32]> {
    let mut k = [0u8; 32];
    getrandom::getrandom(&mut k).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(k)
}

/// Random bytes (session tokens, nonces), hex.
pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::getrandom(&mut b).expect("the system's random source");
    hex(&b)
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Constant-time comparison of two strings.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

impl HostKey {
    /// Read the site's credential, creating it (0640) the first time.
    /// Refuses a file others can read or the group can write: a credential
    /// anyone on the host can read is no credential.
    pub fn load_or_create(site: &Path) -> Result<HostKey> {
        engine_dir(site)?;
        let p = key_path(site);
        match std::fs::read_to_string(&p) {
            Ok(text) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = std::fs::metadata(&p)?.permissions().mode();
                    if mode & 0o027 != 0 {
                        bail!(
                            "{} can be read by other users (mode {:o}): run `chmod 640 {}`",
                            p.display(),
                            mode & 0o777,
                            p.display()
                        );
                    }
                }
                let b = unhex(&text)
                    .filter(|b| b.len() == 32)
                    .with_context(|| format!("{} is not a control key", p.display()))?;
                let mut k = [0u8; 32];
                k.copy_from_slice(&b);
                Ok(HostKey(k))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::write_new(site),
            Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
        }
    }

    /// Only read it (a command must not create the server's key).
    pub fn load(site: &Path) -> Result<HostKey> {
        if !key_path(site).exists() {
            bail!(
                "{} does not exist: `engine serve` creates it when it starts",
                key_path(site).display()
            );
        }
        Self::load_or_create(site)
    }

    /// A new credential, written atomically (the rotate lever).
    pub fn write_new(site: &Path) -> Result<HostKey> {
        let k = random32()?;
        let p = key_path(site);
        let tmp = p.with_extension("key.tmp");
        {
            let mut f = open_mode(&tmp, false, 0o640)?;
            f.write_all(hex(&k).as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &p)?;
        Ok(HostKey(k))
    }

    fn mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&self.0).expect("any key length");
        for p in parts {
            m.update(p);
            m.update(b"|");
        }
        m.finalize().into_bytes().into()
    }

    /// A MAC of `data` for one purpose, as hex (the room's file
    /// manifest); check with [`HostKey::verify`].
    pub fn sign(&self, purpose: &str, data: &[u8]) -> String {
        hex(&self.mac(&[b"sign", purpose.as_bytes(), data]))
    }

    /// Whether `mac` is [`HostKey::sign`]'s for `data` (constant time).
    pub fn verify(&self, purpose: &str, data: &[u8], mac: &str) -> bool {
        same(&self.sign(purpose, data), mac)
    }

    /// Whether `given` is this credential (constant time).
    pub fn matches(&self, given: &str) -> bool {
        same(&hex(&self.0), given.trim())
    }

    /// The credential as sent over the socket.
    pub fn text(&self) -> String {
        hex(&self.0)
    }

    /// A key for the "under attack" passes, derived from this one.
    pub fn derive(&self, what: &str) -> [u8; 32] {
        self.mac(&[b"derive", what.as_bytes()])
    }

    /// A new break-glass token valid for `minutes`, and its confirmation
    /// code.
    pub fn break_glass(&self, minutes: u64) -> (String, String, String) {
        let nonce = random_hex(16);
        let exp = now_unix() + minutes.clamp(1, MAX_MINUTES) * 60;
        let exp_hex = format!("{exp:x}");
        let mac = self.mac(&[b"break-glass", nonce.as_bytes(), exp_hex.as_bytes()]);
        let token = format!("bg1.{nonce}.{exp_hex}.{}", hex(&mac[..16]));
        let code = self.confirm_code(&nonce);
        (token, code, nonce)
    }

    /// The confirmation code of a break-glass nonce.
    pub fn confirm_code(&self, nonce: &str) -> String {
        let m = self.mac(&[b"confirm", nonce.as_bytes()]);
        let n = u64::from_be_bytes(m[..8].try_into().expect("8 bytes")) % 100_000_000;
        format!("{n:08}")
    }

    /// Check a token: its nonce and expiry if it is genuine and current.
    pub fn check_break_glass(&self, token: &str) -> Option<(String, u64)> {
        let mut it = token.trim().split('.');
        let (v, nonce, exp_hex, mac) = (it.next()?, it.next()?, it.next()?, it.next()?);
        if v != "bg1" || it.next().is_some() || nonce.len() != 32 {
            return None;
        }
        let exp = u64::from_str_radix(exp_hex, 16).ok()?;
        let now = now_unix();
        if exp < now || exp > now + MAX_MINUTES * 60 + 60 {
            return None;
        }
        let want = self.mac(&[b"break-glass", nonce.as_bytes(), exp_hex.as_bytes()]);
        same(&hex(&want[..16]), mac).then(|| (nonce.to_string(), exp))
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_file_is_group_readable_only_and_tokens_check() {
        let d = tempfile::tempdir().unwrap();
        let k = HostKey::load_or_create(d.path()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let m = std::fs::metadata(key_path(d.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o640);
            let dm = std::fs::metadata(d.path().join(".engine"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(dm & 0o777, 0o750);
            // A site from before D022 is opened to its group, no further.
            std::fs::set_permissions(key_path(d.path()), std::fs::Permissions::from_mode(0o600))
                .unwrap();
            share_with_group(d.path()).unwrap();
            let m = std::fs::metadata(key_path(d.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o640);
        }
        let again = HostKey::load(d.path()).unwrap();
        assert!(again.matches(&k.text()));
        let (t, code, nonce) = k.break_glass(5);
        assert_eq!(k.check_break_glass(&t).unwrap().0, nonce);
        assert_eq!(code.len(), 8);
        assert_eq!(k.confirm_code(&nonce), code);
        // Tampered, or signed by another key.
        assert!(k.check_break_glass(&t.replace("bg1.", "bg1.0")).is_none());
        let other = HostKey::write_new(d.path()).unwrap();
        assert!(other.check_break_glass(&t).is_none());
        // Others may not read it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(key_path(d.path()), std::fs::Permissions::from_mode(0o644))
                .unwrap();
            assert!(HostKey::load(d.path()).is_err());
            // Nor may the group write it.
            std::fs::set_permissions(key_path(d.path()), std::fs::Permissions::from_mode(0o660))
                .unwrap();
            assert!(HostKey::load(d.path()).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_hosts_folder_is_used_when_it_is_this_sites() {
        let t = tempfile::tempdir().unwrap();
        let (site, root) = (t.path().join("srv/blog"), t.path().join("state"));
        let old = engine_dir(&{
            std::fs::create_dir_all(&site).unwrap();
            site.clone()
        })
        .unwrap();
        assert_eq!(state_dir_in(&root, &site), old);
        // A link there could lead anywhere.
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(t.path(), root.join("blog")).unwrap();
        assert_eq!(state_dir_in(&root, &site), old);
        std::fs::remove_file(root.join("blog")).unwrap();
        std::fs::create_dir(root.join("blog")).unwrap();
        let new = state_dir_in(&root, &site);
        assert_eq!(new, root.join("blog"));

        // An upgrade moves the files; waiting audit entries are joined.
        std::fs::write(old.join("control.key"), "key").unwrap();
        std::fs::write(old.join("control.json"), "old").unwrap();
        std::fs::write(new.join("control.json"), "in use").unwrap();
        std::fs::write(old.join("control-audit.jsonl"), "2\n").unwrap();
        std::fs::write(new.join("control-audit.jsonl"), "1\n").unwrap();
        adopt(&old, &new).unwrap();
        let read = |f: &str| std::fs::read_to_string(new.join(f)).unwrap();
        assert_eq!(read("control.key"), "key");
        assert_eq!(read("control.json"), "in use");
        assert_eq!(read("control-audit.jsonl"), "1\n2\n");
        assert!(!old.join("control.key").exists());
        assert!(!old.join("control-audit.jsonl").exists());
        // Nothing to do, and nothing lost, when both are the same folder.
        adopt(&new, &new).unwrap();
        assert_eq!(read("control.key"), "key");

        // The host made the folder 0700: the key and its folder are opened
        // to the site's group, which holds the room's user (D022).
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o700)).unwrap();
        let key = new.join("control.key");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        share(&old, &key).unwrap();
        assert_eq!((mode(&new), mode(&key)), (0o750, 0o640));
    }
}
