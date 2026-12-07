//! The host credential (`.engine/control.key`) and break-glass links.
//!
//! The credential is 32 random bytes, hex, in a file only the site's owner
//! and the site's group can read (0640, in the 0750 `.engine/` folder with
//! a `.gitignore` of `*`): the group is how the control room's host user,
//! `hammerwright-control`, reads it (D022). It never leaves the host:
//! `engine control` sends it over the control socket, and `engine admin
//! break-glass` signs a link with it. Both work while the database is down, because nothing here
//! touches the database.
//!
//! A break-glass token is `bg1.<nonce>.<expiry>.<mac>`: a random nonce, an
//! expiry (seconds since 1970, hex) and HMAC-SHA256 over both. The server
//! takes each nonce once (kept in memory and in
//! `.engine/break-glass-used` until it expires, so a restart cannot replay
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
    site.join(".engine/control.key")
}

/// Open an existing site's `.engine/` folder (0750) and key (0640) to the
/// site's group, for sites made before D022 (0700 and 0600). Run by the
/// site's own server when it starts; never widens anything to others.
#[cfg(unix)]
pub fn share_with_group(site: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    for (p, want) in [(site.join(".engine"), 0o750), (key_path(site), 0o640)] {
        let m = std::fs::metadata(&p)
            .with_context(|| format!("{}", p.display()))?
            .permissions()
            .mode();
        if m & 0o777 != want && m & 0o027 == 0 {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(want))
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
}
