//! The site key: encrypts TOTP secrets and the site's credentials at rest.
//!
//! Two-factor secrets are as sensitive as passwords but, unlike passwords,
//! cannot be hashed: the server needs them to check codes. They are stored
//! encrypted with ChaCha20-Poly1305 under a key that is *not* in the
//! database, so a copy of the database (a backup, a dump, an SQL injection)
//! does not give away anyone's second factor.
//!
//! The key comes from the environment, `ENGINE_SECRET_KEY` (at least 32
//! characters, e.g. `openssl rand -base64 48`), or from a file named by
//! `[auth] secret_key_file` (a Docker or systemd secret), or from the systemd
//! credential `engine_secret_key`. The text is turned
//! into the cipher key with HMAC-SHA256 under a fixed label, so any long
//! random string works.
//!
//! Stored form: `v1:` + base64(nonce ‖ ciphertext ‖ tag), with the row's
//! identity as associated data (the account id for a TOTP secret, the name
//! for a credential), so a value copied onto another row does not decrypt.
//! Secrets stored before v0.4 (plain base32) are still read, and are encrypted
//! when `engine serve` starts with a key.
//!
//! While the key is being changed, the one before it can be set beside it
//! (`ENGINE_SECRET_KEY_PREVIOUS`): what it sealed still opens, new values use
//! the new key, and `engine keys rotate` seals the old ones again.
//!
//! The fields of accounts have keys of their own: [`crate::userkeys`].

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Environment variable holding the site key.
pub const KEY_ENV: &str = "ENGINE_SECRET_KEY";

/// The key before this one, while `engine keys rotate` hasn't finished.
pub const PREVIOUS_ENV: &str = "ENGINE_SECRET_KEY_PREVIOUS";

/// Where systemd puts a unit's credentials (`LoadCredential=`).
const CREDENTIALS_DIR: &str = "CREDENTIALS_DIRECTORY";

const PREFIX: &str = "v1:";

/// The key, derived; never printed.
#[derive(Clone)]
pub struct SiteKey {
    key: [u8; 32],
    /// Still opens what it sealed; seals nothing.
    previous: Option<[u8; 32]>,
}

/// A secret given as an environment variable, a file or a systemd
/// credential (the variable's name in lower case), in this order. The
/// error names the place, never the content.
pub(crate) fn secret_text(
    env: &dyn Fn(&str) -> Option<String>,
    var: &str,
    setting: &str,
    file: Option<&str>,
) -> Result<Option<(String, String)>> {
    if let Some(v) = env(var).filter(|v| !v.trim().is_empty()) {
        return Ok(Some((v, var.to_string())));
    }
    if let Some(path) = file {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("[auth] {setting}: reading {path}"))?;
        return Ok(Some((text, format!("[auth] {setting} {path}"))));
    }
    if let Some(dir) = env(CREDENTIALS_DIR).filter(|d| !d.is_empty()) {
        let name = var.to_lowercase();
        let what = format!("the systemd credential {name}");
        return match std::fs::read_to_string(std::path::Path::new(&dir).join(&name)) {
            Ok(text) => Ok(Some((text, what))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context(what),
        };
    }
    Ok(None)
}

impl std::fmt::Debug for SiteKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SiteKey(***)")
    }
}

impl SiteKey {
    /// Derive the key from its text form (at least 32 characters).
    pub fn from_text(text: &str) -> Result<Self> {
        let text = text.trim();
        if text.chars().count() < 32 {
            bail!(
                "the site key must be at least 32 characters (make one with `openssl rand -base64 48`)"
            );
        }
        let mut mac =
            <Hmac<Sha256> as Mac>::new_from_slice(text.as_bytes()).expect("any key length");
        mac.update(b"wrought site key v1: totp secrets");
        let mut key = [0u8; 32];
        key.copy_from_slice(&mac.finalize().into_bytes());
        Ok(SiteKey {
            key,
            previous: None,
        })
    }

    /// The same key, which also opens what `previous` sealed.
    pub fn with_previous(mut self, previous: &SiteKey) -> Self {
        self.previous = (previous.key != self.key).then_some(previous.key);
        self
    }

    /// Whether a previous key is set beside this one.
    pub fn has_previous(&self) -> bool {
        self.previous.is_some()
    }

    /// A separate key for another use (`label` names it): the door's token
    /// MAC (`engine_core::door`). Never the cipher key itself.
    pub fn derive(&self, label: &[u8]) -> [u8; 32] {
        derive(&self.key, label)
    }

    /// [`Self::derive`] from the previous key, if one is set.
    #[cfg(feature = "user-keys")]
    pub(crate) fn derive_previous(&self, label: &[u8]) -> Option<[u8; 32]> {
        self.previous.as_ref().map(|k| derive(k, label))
    }

    /// `ENGINE_SECRET_KEY`, else the file `[auth] secret_key_file`, else the
    /// systemd credential `engine_secret_key`, else `None`. The previous key
    /// likewise.
    pub fn load(file: Option<&str>, previous_file: Option<&str>) -> Result<Option<Self>> {
        Self::load_with(&|k| std::env::var(k).ok(), file, previous_file)
    }

    fn load_with(
        env: &dyn Fn(&str) -> Option<String>,
        file: Option<&str>,
        previous_file: Option<&str>,
    ) -> Result<Option<Self>> {
        let one = |var, setting, file| -> Result<Option<Self>> {
            secret_text(env, var, setting, file)?
                .map(|(text, place)| Self::from_text(&text).context(place))
                .transpose()
        };
        let key = one(KEY_ENV, "secret_key_file", file)?;
        let previous = one(PREVIOUS_ENV, "previous_secret_key_file", previous_file)?;
        match (key, previous) {
            (Some(k), Some(p)) => Ok(Some(k.with_previous(&p))),
            (None, Some(_)) => bail!("a previous site key is set, but no site key ({KEY_ENV})"),
            (key, None) => Ok(key),
        }
    }

    /// Encrypt a TOTP secret for account `user_id`.
    pub fn seal(&self, user_id: i64, plain: &str) -> Result<String> {
        self.seal_bound(&aad(user_id), plain)
    }

    /// Decrypt what [`Self::seal`] made for the same account.
    pub fn open(&self, user_id: i64, stored: &str) -> Result<String> {
        self.open_bound(&aad(user_id), stored)
    }

    /// Encrypt `plain`, bound to `aad` (what the value belongs to: opening
    /// it needs the same bytes).
    pub fn seal_bound(&self, aad: &[u8], plain: &str) -> Result<String> {
        let sealed = seal_raw(&self.key, aad, plain.as_bytes())?;
        Ok(format!("{PREFIX}{}", STANDARD_NO_PAD.encode(sealed)))
    }

    /// Decrypt what [`Self::seal_bound`] made for the same `aad`, with this
    /// key or the previous one.
    pub fn open_bound(&self, aad: &[u8], stored: &str) -> Result<String> {
        let bytes = decode(stored)?;
        let plain = std::iter::once(&self.key)
            .chain(&self.previous)
            .find_map(|k| open_raw(k, aad, &bytes))
            .context("a secret does not decrypt with this site key (was the key changed?)")?;
        String::from_utf8(plain).context("decrypted secret is not text")
    }

    /// `stored` sealed again with this key, when only the previous one
    /// opens it. `None`: it is this key's already.
    pub fn reseal_bound(&self, aad: &[u8], stored: &str) -> Result<Option<String>> {
        if open_raw(&self.key, aad, &decode(stored)?).is_some() {
            return Ok(None);
        }
        let plain = self.open_bound(aad, stored)?;
        self.seal_bound(aad, &plain).map(Some)
    }

    /// [`Self::reseal_bound`] for the TOTP secret of account `user_id`.
    pub fn reseal(&self, user_id: i64, stored: &str) -> Result<Option<String>> {
        self.reseal_bound(&aad(user_id), stored)
    }
}

fn derive(key: &[u8; 32], label: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    mac.update(label);
    let mut out = [0u8; 32];
    out.copy_from_slice(&mac.finalize().into_bytes());
    out
}

fn decode(stored: &str) -> Result<Vec<u8>> {
    let raw = stored
        .strip_prefix(PREFIX)
        .context("not an encrypted secret")?;
    STANDARD_NO_PAD
        .decode(raw)
        .context("encrypted secret is not base64")
}

/// nonce ‖ ciphertext ‖ tag under `key`, with a random nonce.
pub(crate) fn seal_raw(key: &[u8; 32], aad: &[u8], plain: &[u8]) -> Result<Vec<u8>> {
    let mut out = vec![0u8; 12];
    getrandom::getrandom(&mut out)
        .map_err(|e| anyhow::anyhow!("the system's random source: {e}"))?;
    let ct = ChaCha20Poly1305::new(Key::from_slice(key))
        .encrypt(Nonce::from_slice(&out), Payload { msg: plain, aad })
        .map_err(|_| anyhow::anyhow!("encrypting a secret failed"))?;
    out.extend_from_slice(&ct);
    Ok(out)
}

/// What [`seal_raw`] made with the same key and `aad`; `None` for anything
/// else.
pub(crate) fn open_raw(key: &[u8; 32], aad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < 12 + 16 {
        return None;
    }
    let (nonce, msg) = sealed.split_at(12);
    ChaCha20Poly1305::new(Key::from_slice(key))
        .decrypt(Nonce::from_slice(nonce), Payload { msg, aad })
        .ok()
}

/// Whether a stored value is encrypted (as opposed to a pre-v0.4 plain
/// base32 secret).
pub fn is_sealed(stored: &str) -> bool {
    stored.starts_with(PREFIX)
}

fn aad(user_id: i64) -> Vec<u8> {
    format!("engine_users.totp_secret:{user_id}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_and_tamper() {
        let k = SiteKey::from_text("0123456789abcdef0123456789abcdef-test").unwrap();
        let s = k.seal(7, "JBSWY3DPEHPK3PXP").unwrap();
        assert!(is_sealed(&s) && !s.contains("JBSWY3DP"));
        assert_ne!(s, k.seal(7, "JBSWY3DPEHPK3PXP").unwrap(), "random nonce");
        assert_eq!(k.open(7, &s).unwrap(), "JBSWY3DPEHPK3PXP");
        assert!(k.open(8, &s).is_err(), "bound to the account");
        let other = SiteKey::from_text("another key that is long enough!!!!").unwrap();
        assert!(other.open(7, &s).is_err());
        // Flip one character in the middle of the ciphertext.
        let mut bad: Vec<char> = s.chars().collect();
        let i = bad.len() / 2;
        bad[i] = if bad[i] == 'A' { 'B' } else { 'A' };
        let bad: String = bad.into_iter().collect();
        assert!(k.open(7, &bad).is_err());
        assert!(SiteKey::from_text("short").is_err());
        assert!(!format!("{k:?}").contains("0123"));
    }
    /// A value written by v0.4 to v0.1.2: the format and the key's label
    /// must never change.
    #[test]
    fn values_of_earlier_versions_open() {
        let k = SiteKey::from_text("0123456789abcdef0123456789abcdef-test").unwrap();
        let old = "v1:AAECAwQFBgcICQoLYeXXCDYe2sF9dF963v9coRGYf9XqzUGu4QPBE2spFCY";
        assert_eq!(k.open(7, old).unwrap(), "JBSWY3DPEHPK3PXP");
    }

    #[test]
    fn the_previous_key_opens_and_never_seals() {
        let old = SiteKey::from_text("the key before this one, 0123456789").unwrap();
        let new = SiteKey::from_text("the key after that one, 01234567890").unwrap();
        let s = old.seal(7, "JBSWY3DPEHPK3PXP").unwrap();
        assert!(new.open(7, &s).is_err());
        let both = new.clone().with_previous(&old);
        assert_eq!(both.open(7, &s).unwrap(), "JBSWY3DPEHPK3PXP");
        let again = both.reseal(7, &s).unwrap().expect("sealed again");
        assert_eq!(new.open(7, &again).unwrap(), "JBSWY3DPEHPK3PXP");
        assert!(both.reseal(7, &again).unwrap().is_none(), "once");
        assert!(both.reseal(8, &s).is_err(), "still bound to the account");
        assert_eq!(both.derive(b"x"), new.derive(b"x"));
    }

    #[test]
    fn the_key_comes_from_the_environment_a_file_or_a_credential() {
        let dir = std::env::temp_dir().join(format!("hw-sitekey-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (e, f, c) = (
            "from the environment 0123456789abcdef",
            "from the file 0123456789abcdef0123456",
            "from the credential 0123456789abcdef0",
        );
        let file = dir.join("file");
        std::fs::write(&file, f).unwrap();
        let file = file.to_str().unwrap();
        let d = dir.to_str().unwrap().to_string();
        let sealed = |t: &str| SiteKey::from_text(t).unwrap().seal(1, "x").unwrap();
        let bare = |k: &str| (k == CREDENTIALS_DIR).then(|| d.clone());
        assert!(SiteKey::load_with(&bare, None, None).unwrap().is_none());
        std::fs::write(dir.join("engine_secret_key"), format!("{c}\n")).unwrap();
        let k = SiteKey::load_with(&bare, None, None).unwrap().unwrap();
        assert!(k.open(1, &sealed(c)).is_ok() && !k.has_previous());
        let k = SiteKey::load_with(&bare, Some(file), None)
            .unwrap()
            .unwrap();
        assert!(k.open(1, &sealed(f)).is_ok() && k.open(1, &sealed(c)).is_err());
        let set = |k: &str| (k == KEY_ENV).then(|| e.to_string());
        let k = SiteKey::load_with(&set, None, Some(file)).unwrap().unwrap();
        assert!(k.open(1, &sealed(e)).is_ok() && k.open(1, &sealed(f)).is_ok());
        let none = |_: &str| None;
        let err = SiteKey::load_with(&none, None, Some(file)).unwrap_err();
        assert!(err.to_string().contains(KEY_ENV), "{err}");
        assert!(SiteKey::load_with(&none, Some("/no/such/key"), None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
