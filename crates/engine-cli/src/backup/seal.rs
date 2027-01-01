//! Encrypted backups (`[backup] encrypt = true`): what goes to the target
//! is sealed first, with a key of its own that is never in the backup
//! (guide `docs/content/docs/backups.md`, "Encryption").
//!
//! A sealed file is a header and chunks:
//!
//! ```text
//! magic (8) | key id (8) | salt (32) | chunk | chunk | ... | last chunk
//! ```
//!
//! * Each chunk is [`CHUNK`] bytes (the last one shorter) under
//!   ChaCha20-Poly1305 (ring), plus its tag. The nonce is the chunk's
//!   number and whether it is the last, so a chunk cut, moved, repeated or
//!   left out does not open.
//! * Each file has its own key: HKDF-SHA256 of the backup key with the
//!   file's random salt, bound to the header and to the file's name in the
//!   target, so a file put in another's place does not open either.
//! * An object's name is a keyed hash (HMAC-SHA256) of its SHA-256: the
//!   same content has the same name, so it is stored once, and the name
//!   says nothing to someone without the key.
//! * Sealed files end in [`SEALED`]; plain ones from before keep theirs.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use ring::{aead, hkdf, hmac};
use sha2::{Digest, Sha256};

use super::{OBJECTS, Store, hex, inside, private_dir, tmp_in};

/// The backup key: `engine backup new-key` makes one.
pub const KEY_ENV: &str = "ENGINE_BACKUP_KEY";
/// Earlier keys, for reading only (more than one: separated by spaces or
/// lines).
pub const PREVIOUS_ENV: &str = "ENGINE_BACKUP_KEY_PREVIOUS";
/// Where systemd puts a unit's credentials (`LoadCredential=`).
const CREDENTIALS_DIR: &str = "CREDENTIALS_DIRECTORY";

/// The ending of a sealed file's name.
pub const SEALED: &str = ".enc";

const KEY_PREFIX: &str = "hwbackup1_";
const MAGIC: &[u8; 8] = b"HWSEAL01";
const HEAD: usize = 48;
const CHUNK: usize = 64 << 10;
const TAG: usize = 16;
/// Up to this size a file for a bucket is sealed in memory (one upload
/// request, as `Bucket::put_file` does); larger ones through a temporary
/// file, which is already sealed.
const IN_MEMORY: u64 = 32 << 20;

/// `[backup] encrypt`, `key_file` and `previous_key_file`.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub encrypt: bool,
    pub key_file: Option<PathBuf>,
    pub previous_key_file: Option<PathBuf>,
}

/// One backup key, with what is derived from it. Never printed.
pub struct Key {
    /// Which key a file was sealed with: in its header, not secret.
    id: [u8; 8],
    files: [u8; 32],
    names: hmac::Key,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Key({})", hex(&self.id))
    }
}

/// ring's `KeyType` for 32 bytes of HKDF output.
struct Len32;
impl hkdf::KeyType for Len32 {
    fn len(&self) -> usize {
        32
    }
}

impl Key {
    pub fn same_as(&self, other: &Key) -> bool {
        self.id == other.id
    }

    pub fn parse(text: &str) -> Result<Key> {
        let digits = text
            .trim()
            .strip_prefix(KEY_PREFIX)
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("not a backup key (make one with `engine backup new-key`)")?;
        let mut raw = [0u8; 32];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).expect("hex digits");
        }
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, b"hammerwright backup v1").extract(&raw);
        let derive = |label: &[u8]| {
            let mut out = [0u8; 32];
            prk.expand(&[label], Len32)
                .and_then(|o| o.fill(&mut out))
                .expect("32 bytes of HKDF output");
            out
        };
        let mut id = [0u8; 8];
        id.copy_from_slice(&derive(b"key id")[..8]);
        Ok(Key {
            id,
            files: derive(b"files"),
            names: hmac::Key::new(hmac::HMAC_SHA256, &derive(b"names")),
        })
    }

    /// Where the content with this SHA-256 is stored.
    pub fn object(&self, sha: &str) -> String {
        let name = hex(hmac::sign(&self.names, sha.as_bytes()).as_ref());
        format!("{OBJECTS}{}/{name}{SEALED}", &name[..2])
    }

    /// The key of one file: its salt, its header and its name.
    fn file_key(&self, head: &[u8; HEAD], name: &str) -> aead::LessSafeKey {
        let key = hkdf::Salt::new(hkdf::HKDF_SHA256, &head[16..])
            .extract(&self.files)
            .expand(&[&head[..16], name.as_bytes()], &aead::CHACHA20_POLY1305)
            .map(aead::UnboundKey::from)
            .expect("a key's length of HKDF output");
        aead::LessSafeKey::new(key)
    }

    /// Seal what `from` has as the target's file `name`: the SHA-256 of
    /// the plain bytes and of the sealed ones.
    fn seal(&self, name: &str, from: &mut dyn Read, to: &mut dyn Write) -> Result<Sums> {
        let mut head = [0u8; HEAD];
        head[..8].copy_from_slice(MAGIC);
        head[8..16].copy_from_slice(&self.id);
        getrandom::getrandom(&mut head[16..]).map_err(|e| anyhow::anyhow!("random: {e}"))?;
        let key = self.file_key(&head, name);
        let (mut plain, mut sealed) = (Sha256::new(), Sha256::new());
        sealed.update(head);
        to.write_all(&head)?;
        // One byte more than a chunk says whether this one is the last.
        let mut buf = vec![0u8; CHUNK + 1];
        let mut have = 0;
        for n in 0u64.. {
            have += fill(from, &mut buf[have..])?;
            let last = have <= CHUNK;
            let len = have.min(CHUNK);
            let next = buf[CHUNK];
            plain.update(&buf[..len]);
            let tag = key
                .seal_in_place_separate_tag(nonce(n, last), aead::Aad::empty(), &mut buf[..len])
                .map_err(|_| anyhow::anyhow!("encrypting {name}"))?;
            sealed.update(&buf[..len]);
            sealed.update(tag.as_ref());
            to.write_all(&buf[..len])?;
            to.write_all(tag.as_ref())?;
            if last {
                break;
            }
            buf[0] = next;
            have = 1;
        }
        Ok(Sums {
            sha: hex(&plain.finalize()),
            sealed_sha: hex(&sealed.finalize()),
        })
    }
}

struct Sums {
    sha: String,
    sealed_sha: String,
}

/// The chunk's number and whether it is the file's last. The key is one
/// file's alone, so a nonce is never used twice.
fn nonce(n: u64, last: bool) -> aead::Nonce {
    let mut b = [0u8; 12];
    b[3..11].copy_from_slice(&n.to_be_bytes());
    b[11] = last as u8;
    aead::Nonce::assume_unique_for_key(b)
}

/// Read until `buf` is full or the end.
fn fill(from: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match from.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// A new key's text.
pub fn new_key() -> Result<String> {
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(format!("{KEY_PREFIX}{}", hex(&raw)))
}

/// `engine backup new-key`: the key alone on standard output (or in a new
/// private file), the advice on standard error.
pub fn new_key_cmd(out: Option<&Path>) -> Result<()> {
    let key = new_key()?;
    match out {
        None => println!("{key}"),
        Some(p) => {
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(p)
                .with_context(|| format!("making {} (never overwritten)", p.display()))?;
            writeln!(f, "{key}")?;
            f.sync_all()?;
            eprintln!("Wrote a new backup key to {}.", p.display());
        }
    }
    eprintln!(
        "Keep a copy of this key away from this machine and away from the backups: without it \
         an encrypted backup can't be restored by anyone, and beside the backups it protects \
         nothing.\nGive it to the engine as {KEY_ENV}, [backup] key_file or the systemd \
         credential {}, and set [backup] encrypt = true.",
        KEY_ENV.to_lowercase()
    );
    Ok(())
}

/// The keys at hand.
#[derive(Debug, Default)]
pub struct Keys {
    /// Seals new files; none: backups are stored plain.
    write: Option<Arc<Key>>,
    /// Open what is there: the current key, then the earlier ones.
    read: Vec<Arc<Key>>,
}

impl Keys {
    pub fn load(s: &Settings) -> Result<Keys> {
        Self::load_from(s, &|k| std::env::var(k).ok())
    }

    fn load_from(s: &Settings, env: &dyn Fn(&str) -> Option<String>) -> Result<Keys> {
        let current = secret(env, KEY_ENV, "key_file", s.key_file.as_deref())?;
        let earlier = secret(
            env,
            PREVIOUS_ENV,
            "previous_key_file",
            s.previous_key_file.as_deref(),
        )?;
        let mut keys = Keys::default();
        if let Some((text, place)) = &current {
            if env("ENGINE_SECRET_KEY").is_some_and(|k| k.trim() == text.trim()) {
                bail!("{place} is the site key too: the backups need a key of their own");
            }
            let key = Arc::new(Key::parse(text).with_context(|| place.clone())?);
            keys.read.push(key.clone());
            keys.write = s.encrypt.then_some(key);
        } else if s.encrypt {
            bail!(
                "[backup] encrypt is on but there is no backup key: set {KEY_ENV}, [backup] \
                 key_file or the systemd credential {} (`engine backup new-key` makes one)",
                KEY_ENV.to_lowercase()
            );
        }
        if let Some((text, place)) = &earlier {
            for t in text.split_whitespace() {
                let key = Key::parse(t).with_context(|| place.clone())?;
                if keys.read.iter().all(|k| k.id != key.id) {
                    keys.read.push(Arc::new(key));
                }
            }
        }
        Ok(keys)
    }

    /// The key new files are sealed with, if they are.
    pub fn write(&self) -> Option<&Arc<Key>> {
        self.write.as_ref()
    }

    pub fn encrypts(&self) -> bool {
        self.write.is_some()
    }

    /// Whether earlier keys are set beside the current one.
    pub fn has_earlier(&self) -> bool {
        self.read.len() > 1
    }

    /// Open the sealed file `name`: the size and SHA-256 of the plain bytes
    /// and the key it was sealed with. Bytes are written as their chunk is
    /// checked, so on an error the caller drops what was written.
    fn open(
        &self,
        name: &str,
        from: &mut dyn Read,
        to: &mut dyn Write,
    ) -> Result<(u64, String, Arc<Key>)> {
        let mut head = [0u8; HEAD];
        if fill(from, &mut head)? < HEAD || &head[..8] != MAGIC {
            bail!("{name} is damaged: it does not start as an encrypted backup file");
        }
        let Some(k) = self.read.iter().find(|k| k.id == head[8..16]) else {
            let id = hex(&head[8..16]);
            if self.read.is_empty() {
                bail!(
                    "{name} is encrypted (key {id}) and no backup key is set: set {KEY_ENV} or \
                     [backup] key_file"
                );
            }
            bail!(
                "{name} is encrypted with another key ({id}) than the ones set ({}): set that \
                 one as {PREVIOUS_ENV} or [backup] previous_key_file",
                self.read
                    .iter()
                    .map(|k| hex(&k.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        };
        let key = k.file_key(&head, name);
        let mut hash = Sha256::new();
        let mut size = 0;
        let mut buf = vec![0u8; CHUNK + TAG + 1];
        let mut have = 0;
        for n in 0u64.. {
            have += fill(from, &mut buf[have..])?;
            let last = have <= CHUNK + TAG;
            let len = have.min(CHUNK + TAG);
            let next = buf[CHUNK + TAG];
            let plain = key
                .open_in_place(nonce(n, last), aead::Aad::empty(), &mut buf[..len])
                .map_err(|_| {
                    anyhow::anyhow!(
                        "{name} does not open: it was changed, cut short or put in another \
                         file's place"
                    )
                })?;
            hash.update(&*plain);
            to.write_all(plain)?;
            size += plain.len() as u64;
            if last {
                break;
            }
            buf[0] = next;
            have = 1;
        }
        Ok((size, hex(&hash.finalize()), k.clone()))
    }

    /// Open a small sealed file (a manifest) in memory.
    pub fn open_bytes(&self, name: &str, sealed: &[u8]) -> Result<(Vec<u8>, Arc<Key>)> {
        let mut out = Vec::with_capacity(sealed.len());
        let (_, _, key) = self.open(name, &mut &sealed[..], &mut out)?;
        Ok((out, key))
    }
}

/// A key given as an environment variable, a file or a systemd credential
/// (the variable's name in lower case), in this order, with the place it
/// came from. An error names the place, never the content.
fn secret(
    env: &dyn Fn(&str) -> Option<String>,
    var: &str,
    setting: &str,
    file: Option<&Path>,
) -> Result<Option<(String, String)>> {
    if let Some(v) = env(var).filter(|v| !v.trim().is_empty()) {
        return Ok(Some((v, var.to_string())));
    }
    if let Some(path) = file {
        use std::os::unix::fs::PermissionsExt;
        let what = format!("[backup] {setting} {}", path.display());
        let mut f = fs::File::open(path).with_context(|| what.clone())?;
        let meta = f.metadata().with_context(|| what.clone())?;
        // The group may read it: PostgreSQL's archive_command often runs as
        // another user than the site.
        let mode = meta.permissions().mode() & 0o777;
        if !meta.is_file() || mode & 0o027 != 0 {
            bail!(
                "{what} has mode {mode:o}: make it a file only its owner can write and only its \
                 owner and group can read (0600 or 0640)"
            );
        }
        let mut text = String::new();
        f.read_to_string(&mut text).with_context(|| what.clone())?;
        return Ok(Some((text, what)));
    }
    if let Some(dir) = env(CREDENTIALS_DIR).filter(|d| !d.is_empty()) {
        let name = var.to_lowercase();
        let what = format!("the systemd credential {name}");
        return match fs::read_to_string(Path::new(&dir).join(&name)) {
            Ok(text) => Ok(Some((text, what))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context(what),
        };
    }
    Ok(None)
}

/// With encryption on, no plain file or key may lie in the target, and no
/// key where the backup reads or the site is served from.
pub fn check_places(s: &Settings, to: &Store, staging: &Path, read: &[&Path]) -> Result<()> {
    let mut never: Vec<&Path> = read.to_vec();
    never.push(staging);
    if let Store::Folder(root) = to {
        if s.encrypt && inside(staging, root) {
            bail!(
                "[backup] staging {} is inside the target: it holds plain files while a backup \
                 runs, so with encrypt = true it must be outside",
                staging.display()
            );
        }
        never.push(root);
    }
    for (what, f) in [
        ("key_file", &s.key_file),
        ("previous_key_file", &s.previous_key_file),
    ] {
        if let Some(f) = f
            && let Some(d) = never.iter().find(|d| inside(f, d))
        {
            bail!(
                "[backup] {what} {} is inside {}: keep the key away from the backups and from \
                 what is backed up",
                f.display(),
                d.display()
            );
        }
    }
    Ok(())
}

/// Removes a temporary file, whatever happens.
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Files on their way into the target, sealed. A folder target's wait under
/// a temporary name until a batch of them is synced at once (each `fsync` of
/// its own waits for the disk, about 1,000 times for a small database), and
/// only then get their names: a name in the target always has its whole
/// content. Call [`Puts::finish`] before writing the manifest.
pub(super) struct Puts<'a> {
    store: &'a Store,
    key: &'a Key,
    staging: &'a Path,
    waiting: Vec<(Temp, PathBuf)>,
    bytes: u64,
}

/// A batch is synced at this many files or bytes.
const BATCH_FILES: usize = 256;
const BATCH_BYTES: u64 = 256 << 20;

impl<'a> Puts<'a> {
    pub(super) fn new(store: &'a Store, key: &'a Key, staging: &'a Path) -> Puts<'a> {
        Puts {
            store,
            key,
            staging,
            waiting: Vec::new(),
            bytes: 0,
        }
    }

    /// Seal the file at `path` (its SHA-256 is `sha`) and store it as `name`.
    pub(super) async fn put(&mut self, name: &str, path: &Path, sha: &str) -> Result<()> {
        let mut from = fs::File::open(path).with_context(|| format!("{}", path.display()))?;
        // The name comes from the content, so content that changed since it
        // was hashed would be found wrong only by a restore.
        let same = |s: &Sums| {
            if s.sha != sha {
                bail!("{} changed while it was backed up", path.display());
            }
            Ok(())
        };
        let len = from.metadata()?.len();
        match self.store {
            Store::Folder(root) => {
                let (tmp, sums) = self.to_temp(root, name, &mut from)?;
                same(&sums)?;
                self.waiting.push((tmp, root.join(name)));
                self.bytes += len;
                if self.waiting.len() >= BATCH_FILES || self.bytes >= BATCH_BYTES {
                    self.finish()?;
                }
                Ok(())
            }
            #[cfg(feature = "s3")]
            Store::Bucket(_) if len <= IN_MEMORY => {
                let mut body = Vec::with_capacity(sealed_len(len as usize));
                same(&self.key.seal(name, &mut from, &mut body)?)?;
                self.store.put_bytes(name, &body).await
            }
            #[cfg(feature = "s3")]
            Store::Bucket(_) => {
                let (tmp, sums) = self.to_temp(self.staging, name, &mut from)?;
                same(&sums)?;
                self.store
                    .put_file(name, &tmp.0, &sums.sealed_sha, false)
                    .await
            }
        }
    }

    fn to_temp(&self, root: &Path, name: &str, from: &mut dyn Read) -> Result<(Temp, Sums)> {
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = Temp(tmp_in(root)?);
        let mut to = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp.0)?;
        let sums = self.key.seal(name, from, &mut to)?;
        Ok((tmp, sums))
    }

    /// Sync what waits and give it its names.
    pub(super) fn finish(&mut self) -> Result<()> {
        let mut dirs = std::collections::BTreeSet::new();
        let tmps: Vec<&Path> = self.waiting.iter().map(|(t, _)| t.0.as_path()).collect();
        sync_files(&tmps)?;
        for (tmp, dest) in &self.waiting {
            let dir = dest.parent().expect("a parent");
            if dirs.insert(dir) {
                private_dir(dir)?;
            }
            fs::rename(&tmp.0, dest).with_context(|| format!("{}", dest.display()))?;
        }
        sync_files(&dirs.into_iter().collect::<Vec<_>>())?;
        self.waiting.clear();
        self.bytes = 0;
        Ok(())
    }
}

/// `fsync` files or folders, several at a time: the disk then writes them
/// together.
pub(super) fn sync_files(paths: &[&Path]) -> Result<()> {
    let each = paths.len().div_ceil(16).max(1);
    std::thread::scope(|s| {
        let threads: Vec<_> = paths
            .chunks(each)
            .map(|some| {
                s.spawn(move || {
                    some.iter().try_for_each(|p| {
                        fs::File::open(p)
                            .and_then(|f| f.sync_all())
                            .with_context(|| format!("syncing {}", p.display()))
                    })
                })
            })
            .collect();
        threads
            .into_iter()
            .try_for_each(|t| t.join().expect("syncing does not panic"))
    })
}

fn sealed_len(plain: usize) -> usize {
    HEAD + plain + (plain / CHUNK + 1) * TAG
}

impl Store {
    /// Seal `body` and store it as `name`.
    pub(super) async fn put_sealed_bytes(&self, key: &Key, name: &str, body: &[u8]) -> Result<()> {
        let mut out = Vec::with_capacity(sealed_len(body.len()));
        key.seal(name, &mut &body[..], &mut out)?;
        self.put_bytes(name, &out).await
    }

    /// Fetch the sealed file `name` and open it into `dest`: the size and
    /// SHA-256 of the plain bytes, or `None` when it isn't there. After an
    /// error nothing is left at `dest`. Not synced, as [`Store::get_file`].
    pub(super) async fn get_sealed(
        &self,
        keys: &Keys,
        name: &str,
        dest: &Path,
    ) -> Result<Option<(u64, String)>> {
        // A bucket's file is fetched beside `dest` first, still sealed.
        let mut fetched: Option<Temp> = None;
        let src = match self {
            Store::Folder(root) => root.join(name),
            #[cfg(feature = "s3")]
            Store::Bucket(_) => {
                let mut p = dest.as_os_str().to_owned();
                p.push(".sealed");
                let t = fetched.insert(Temp(PathBuf::from(p)));
                if self.get_file(name, &t.0).await?.is_none() {
                    return Ok(None);
                }
                t.0.clone()
            }
        };
        let mut from = match fs::File::open(&src) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("{}", src.display())),
        };
        let mut to = fs::File::create(dest).with_context(|| format!("{}", dest.display()))?;
        let got = keys
            .open(name, &mut from, &mut to)
            .map(|(size, sha, _)| (size, sha));
        if got.is_err() {
            let _ = fs::remove_file(dest);
        }
        got.map(Some)
    }

    /// Whether the sealed file `name` holds the content with this SHA-256;
    /// `None` when it isn't there. It is read whole, so what says "the same"
    /// is authenticated; only a retry of `wal-push` gets here.
    pub(super) async fn sealed_is(
        &self,
        keys: &Keys,
        name: &str,
        sha: &str,
        staging: &Path,
    ) -> Result<Option<bool>> {
        let sealed: Temp;
        let mut from: Box<dyn Read> = match self {
            Store::Folder(root) => match fs::File::open(root.join(name)) {
                Ok(f) => Box::new(f),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            },
            #[cfg(feature = "s3")]
            Store::Bucket(_) => {
                if self.sha_of(name).await?.is_none() {
                    return Ok(None);
                }
                private_dir(staging)?;
                sealed = Temp(tmp_in(staging)?);
                if self.get_file(name, &sealed.0).await?.is_none() {
                    return Ok(None);
                }
                Box::new(fs::File::open(&sealed.0)?)
            }
        };
        let (_, got, _) = keys.open(name, &mut from, &mut std::io::sink())?;
        Ok(Some(got == sha))
    }
}

/// `engine doctor`: how the backups are stored, and what to do about it.
pub fn doctor_report(s: &Settings, bucket: bool) -> String {
    let mut out = String::from("\nBackups\n");
    let keys = Keys::load(s);
    match &keys {
        Err(e) => out.push_str(&format!("  warning: no backup can run: {e:#}\n")),
        Ok(k) => match k.write() {
            Some(key) => out.push_str(&format!(
                "  encrypted with key {} ({} earlier key(s) for reading)\n",
                hex(&key.id),
                k.read.len() - 1
            )),
            None => {
                out.push_str("  not encrypted\n");
                if bucket {
                    out.push_str(
                        "  warning: the target is a bucket: whoever can read it can read the \
                         whole database.\n  Make a key with `engine backup new-key` and set \
                         [backup] encrypt = true\n",
                    );
                }
                if !k.read.is_empty() {
                    out.push_str(
                        "  warning: a backup key is set but [backup] encrypt is not: new backups \
                         are stored plain\n",
                    );
                }
            }
        },
    }
    out
}

#[cfg(test)]
mod tests;
