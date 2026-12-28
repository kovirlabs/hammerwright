//! Uploads that arrive in parts and go on after a lost connection or a
//! restart (DECISIONS.md, "Resumable uploads").
//!
//! An open upload is a folder the engine names, in `<media dir>/partial/`,
//! beside `public/` and `private/` and under no served path:
//!
//! * `meta.json`: who started it, the name and size they gave. Written
//!   once. Its lock is held while the upload is being finished.
//! * `part`: the bytes so far. Its length *is* the offset, so there is no
//!   second record that could disagree after a crash. Its lock is held for
//!   each write.
//! * `done`: once finished, the number of the file in the library, so a
//!   repeated finish gives the same answer instead of a second file.
//!
//! **Every write checks, under the lock, that the file ends where the
//! write begins.** A retry after a lost answer, two appends at once, or a
//! dead connection waking up late can therefore never put a byte anywhere
//! but at its own offset; the one that comes too late is told the right
//! one. Locks are the file system's (`flock`), so they also hold between
//! the two engines of a hand-over and are gone when a process dies.
//!
//! Nothing here looks into the bytes: [`Partials::finish`] hands them to
//! [`MediaStore::upload`], the one way into the library.

use std::fs::{File, OpenOptions, TryLockError};
use std::future::Future;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use futures_core::Stream;
use serde::{Deserialize, Serialize};

use crate::library::Details;
use crate::store::{Media, MediaError, MediaStore, Upload};

/// Open uploads one account may have.
pub const PER_ACCOUNT: usize = 10;
/// Open uploads a site may have.
pub const PER_SITE: usize = 100;
/// An upload nothing was added to for this long is removed (a finished
/// one's `done` note too).
pub const EXPIRES: Duration = Duration::from_secs(24 * 3600);
/// One without a single byte (the answer to its creation was lost, most
/// likely) goes sooner: starting again costs nothing.
pub const EMPTY_EXPIRES: Duration = Duration::from_secs(15 * 60);
/// At [`PER_ACCOUNT`], the account's longest idle upload makes room for a
/// new one when it was idle this long.
const IDLE_MAKES_ROOM: Duration = Duration::from_secs(3600);
/// Bytes gathered in memory before they are written.
const BUFFER: usize = 128 * 1024;

/// Why a part was refused.
#[derive(Debug, thiserror::Error)]
pub enum PartialError {
    /// No such upload, an expired one, or another account's.
    #[error("no such upload; start again")]
    NotFound,
    #[error("the upload is at {offset}")]
    WrongOffset { offset: u64 },
    #[error("the upload is not complete: it is at {offset} of {length}")]
    Incomplete { offset: u64, length: u64 },
    #[error("more bytes than the {length} announced")]
    TooLong { length: u64 },
    #[error("too many unfinished uploads; finish or cancel one first")]
    TooMany,
    #[error("the upload is being finished; ask again in a moment")]
    Busy,
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Media(#[from] MediaError),
}

impl From<std::io::Error> for PartialError {
    fn from(e: std::io::Error) -> Self {
        PartialError::Media(e.into())
    }
}

type Result<T> = std::result::Result<T, PartialError>;

#[derive(Serialize, Deserialize)]
struct Meta {
    owner: i64,
    filename: String,
    length: u64,
}

/// Where an upload is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub offset: u64,
    pub length: u64,
    /// When it is removed if nothing more arrives (Unix seconds).
    pub expires: i64,
}

/// The open uploads of a site's media library. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Partials {
    store: MediaStore,
    idle: Duration,
    longest: Duration,
}

impl MediaStore {
    /// Uploads that arrive in parts.
    pub fn partials(&self) -> Partials {
        Partials {
            store: self.clone(),
            idle: Duration::from_secs(20),
            longest: Duration::from_secs(60),
        }
    }
}

/// An id made by [`Partials::create`]: nothing else reaches a path.
fn is_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn not_found(e: std::io::Error) -> PartialError {
    if e.kind() == ErrorKind::NotFound {
        PartialError::NotFound
    } else {
        e.into()
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| PartialError::from(std::io::Error::other(e)))?
}

/// Run `fut` to its end even if the caller goes away (a request whose
/// connection is lost), in the caller's compartment.
async fn detached<T: Send + 'static>(
    fut: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let task = match engine_core::compartments::current() {
        Some(s) => tokio::spawn(engine_core::compartments::within(
            s.compartment,
            s.registry,
            fut,
        )),
        None => tokio::spawn(fut),
    };
    task.await
        .map_err(|e| PartialError::from(std::io::Error::other(e)))?
}

/// One upload on disk.
struct Open {
    dir: PathBuf,
    meta: Meta,
    offset: u64,
    /// The library's number, once finished.
    done: Option<i64>,
    /// When something last happened to it.
    touched: SystemTime,
}

impl Open {
    fn read(dir: PathBuf) -> std::io::Result<Open> {
        let meta = serde_json::from_slice(&std::fs::read(dir.join("meta.json"))?)
            .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))?;
        let mut open = Open {
            meta,
            offset: 0,
            done: None,
            touched: SystemTime::UNIX_EPOCH,
            dir,
        };
        // `done` is written before `part` goes: looked at second, one of
        // them is always found.
        match std::fs::metadata(open.dir.join("part")) {
            Ok(m) => {
                open.offset = m.len();
                open.touched = m.modified()?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        match std::fs::read_to_string(open.dir.join("done")) {
            Ok(id) => {
                open.done = Some(id.trim().parse().map_err(std::io::Error::other)?);
                open.offset = open.meta.length;
                open.touched = std::fs::metadata(open.dir.join("done"))?.modified()?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if open.touched == SystemTime::UNIX_EPOCH {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
        Ok(open)
    }

    fn expires(&self) -> SystemTime {
        self.touched
            + if self.offset == 0 {
                EMPTY_EXPIRES
            } else {
                EXPIRES
            }
    }

    fn expired(&self) -> bool {
        self.expires() <= SystemTime::now()
    }

    fn idle(&self) -> Duration {
        self.touched.elapsed().unwrap_or_default()
    }

    fn progress(&self) -> Progress {
        Progress {
            offset: self.offset,
            length: self.meta.length,
            expires: self
                .expires()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64),
        }
    }

    /// The right to finish or remove it, held until the file is dropped.
    fn claim(&self) -> Result<File> {
        let f = File::open(self.dir.join("meta.json")).map_err(not_found)?;
        match f.try_lock() {
            Ok(()) if f.metadata()?.nlink() == 0 => Err(PartialError::NotFound),
            Ok(()) => Ok(f),
            Err(TryLockError::WouldBlock) => Err(PartialError::Busy),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Remove it, unless it is being finished.
    fn remove(&self) -> Result<()> {
        let _claim = self.claim()?;
        std::fs::remove_dir_all(&self.dir).map_err(not_found)
    }
}

/// Write `data` at `offset` if the part ends there.
fn write_at(dir: &Path, offset: u64, data: &[u8]) -> Result<()> {
    engine_core::storage::admit(dir, data.len() as u64)
        .map_err(|e| MediaError::Other(anyhow::Error::from(e).context("part not stored")))?;
    let f = OpenOptions::new()
        .write(true)
        .open(dir.join("part"))
        .map_err(not_found)?;
    f.lock()?;
    let m = f.metadata()?;
    // Removed while this waited.
    if m.nlink() == 0 {
        return Err(PartialError::NotFound);
    }
    if m.len() != offset {
        return Err(PartialError::WrongOffset { offset: m.len() });
    }
    if let Err(e) = f.write_all_at(data, offset) {
        // A disk filled half way: nothing of this write stays.
        let _ = f.set_len(offset);
        return Err(e.into());
    }
    Ok(())
}

/// The file name in a tus `Upload-Metadata` header (`key base64, ...`);
/// other keys are ignored.
pub fn filename(metadata: &str) -> Option<String> {
    use base64::Engine as _;
    let value = metadata
        .split(',')
        .find_map(|pair| pair.trim().strip_prefix("filename "))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .ok()?;
    String::from_utf8(bytes).ok().filter(|n| !n.is_empty())
}

/// The next piece of a body; `None` at its end or when it broke off.
async fn next(body: &mut axum::body::BodyDataStream) -> Option<axum::body::Bytes> {
    std::future::poll_fn(|cx| Pin::new(&mut *body).poll_next(cx))
        .await
        .and_then(|r| r.ok())
}

impl Partials {
    /// End an append when nothing arrives for `idle`, or after `longest`
    /// in all (tests; 20 s and 60 s, within the admin's request deadline).
    pub fn with_times(mut self, idle: Duration, longest: Duration) -> Self {
        self.idle = idle;
        self.longest = longest;
        self
    }

    fn root(&self) -> PathBuf {
        self.store.root().join("partial")
    }

    /// `owner`'s upload `id`. Everything else is [`PartialError::NotFound`].
    fn open(&self, owner: i64, id: &str) -> Result<Open> {
        if !is_id(id) {
            return Err(PartialError::NotFound);
        }
        let open = Open::read(self.root().join(id)).map_err(not_found)?;
        if open.meta.owner != owner || open.expired() {
            return Err(PartialError::NotFound);
        }
        Ok(open)
    }

    /// Start an upload of `length` bytes; its id and where it is.
    pub async fn create(
        &self,
        owner: i64,
        filename: &str,
        length: u64,
    ) -> Result<(String, Progress)> {
        let cfg = self.store.config();
        if length == 0 {
            return Err(PartialError::Invalid("the file is empty"));
        }
        if length > cfg.max_bytes() {
            return Err(PartialError::Media(MediaError::TooLarge {
                max_mb: cfg.max_mb,
            }));
        }
        let meta = Meta {
            owner,
            // As much as the library keeps of it.
            filename: filename.chars().take(255).collect(),
            length,
        };
        let this = self.clone();
        blocking(move || this.create_now(&meta)).await
    }

    fn create_now(&self, meta: &Meta) -> Result<(String, Progress)> {
        let root = self.root();
        engine_core::storage::admit(&root, meta.length)
            .map_err(|e| MediaError::Other(anyhow::Error::from(e).context("upload not started")))?;
        // The media folder itself stays readable (Caddy may serve `public/`
        // as another user); only this one is the engine's alone.
        std::fs::create_dir_all(self.store.root())?;
        let mut private = std::fs::DirBuilder::new();
        private.mode(0o700);
        match private.create(&root) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let _site = self.lock_site()?;
        let open = self.sweep_locked()?;
        let mut mine: Vec<&Open> = open.iter().filter(|o| o.meta.owner == meta.owner).collect();
        let mut total = open.len();
        if mine.len() >= PER_ACCOUNT {
            mine.sort_by_key(|o| o.touched);
            let oldest = mine[0];
            if oldest.idle() < IDLE_MAKES_ROOM || oldest.remove().is_err() {
                return Err(PartialError::TooMany);
            }
            total -= 1;
        }
        if total >= PER_SITE {
            return Err(PartialError::TooMany);
        }
        let mut b = [0u8; 16];
        getrandom::getrandom(&mut b).expect("the operating system's random source");
        let id: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let dir = root.join(&id);
        private.create(&dir)?;
        let write = |name: &str, data: &[u8]| {
            let f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.join(name))?;
            f.write_all_at(data, 0)
        };
        let made = serde_json::to_vec(meta)
            .map_err(std::io::Error::other)
            .and_then(|m| write("meta.json", &m))
            .and_then(|()| write("part", b""))
            .and_then(|()| Open::read(dir.clone()));
        match made {
            Ok(o) => Ok((id, o.progress())),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(e.into())
            }
        }
    }

    /// Held while uploads are counted, started or swept.
    fn lock_site(&self) -> std::io::Result<File> {
        let f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.root().join(".lock"))?;
        f.lock()?;
        Ok(f)
    }

    /// Remove what expired or was left half made; the unfinished uploads
    /// that stay.
    fn sweep_locked(&self) -> std::io::Result<Vec<Open>> {
        let mut open = Vec::new();
        for e in std::fs::read_dir(self.root())? {
            let e = e?;
            if !e.file_name().to_str().is_some_and(is_id) {
                continue;
            }
            match Open::read(e.path()) {
                Ok(o) if o.expired() => {
                    // Busy: being finished now, gone at the next sweep.
                    let _ = o.remove();
                }
                Ok(o) if o.done.is_none() => open.push(o),
                Ok(_) => {}
                // Cancelled this moment, or its creation was cut off.
                Err(why) if matches!(why.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => {
                    let _ = std::fs::remove_dir_all(e.path());
                }
                // Not known to be broken: nobody's upload is thrown away.
                Err(why) => return Err(why),
            }
        }
        Ok(open)
    }

    /// Remove expired uploads; how many are still open.
    pub async fn sweep(&self) -> Result<usize> {
        let this = self.clone();
        blocking(move || {
            if !this.root().is_dir() {
                return Ok(0);
            }
            let _site = this.lock_site()?;
            Ok(this.sweep_locked()?.len())
        })
        .await
    }

    /// Where `owner`'s upload `id` is.
    pub async fn progress(&self, owner: i64, id: &str) -> Result<Progress> {
        let (this, id) = (self.clone(), id.to_string());
        blocking(move || Ok(this.open(owner, &id)?.progress())).await
    }

    /// Add `body` at `offset`. What arrived is kept when the connection
    /// breaks off, stalls or takes too long: the answer (or the next
    /// [`Partials::progress`]) says how far it got. `announced` is the
    /// body's length, when known, to refuse too long a one unread.
    pub async fn append(
        &self,
        owner: i64,
        id: &str,
        offset: u64,
        announced: Option<u64>,
        body: Body,
    ) -> Result<Progress> {
        let (this, name) = (self.clone(), id.to_string());
        let open = blocking(move || this.open(owner, &name)).await?;
        if offset != open.offset {
            return Err(PartialError::WrongOffset {
                offset: open.offset,
            });
        }
        let length = open.meta.length;
        // The limit may have been lowered since it was started.
        let cfg = self.store.config();
        if length > cfg.max_bytes() {
            return Err(PartialError::Media(MediaError::TooLarge {
                max_mb: cfg.max_mb,
            }));
        }
        let room = length - offset;
        if announced.is_some_and(|n| n > room) {
            return Err(PartialError::TooLong { length });
        }
        let this = self.clone();
        let dir = open.dir;
        // Not ended with the request: when the connection is lost, what
        // was read and not yet written would be.
        detached(async move { this.receive(dir, offset, length, body).await }).await?;
        self.progress(owner, id).await
    }

    async fn receive(&self, dir: PathBuf, mut at: u64, length: u64, body: Body) -> Result<()> {
        let mut body = body.into_data_stream();
        let end = tokio::time::Instant::now() + self.longest;
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let until = end.min(tokio::time::Instant::now() + self.idle);
            let piece = tokio::time::timeout_at(until, next(&mut body))
                .await
                .ok()
                .flatten();
            if let Some(p) = &piece {
                // Without a Content-Length it shows only now.
                if at + (buf.len() + p.len()) as u64 > length {
                    return Err(PartialError::TooLong { length });
                }
                buf.extend_from_slice(p);
            }
            if buf.len() >= BUFFER || (piece.is_none() && !buf.is_empty()) {
                let (d, data) = (dir.clone(), std::mem::take(&mut buf));
                buf = blocking(move || {
                    write_at(&d, at, &data)?;
                    Ok(data)
                })
                .await?;
                at += buf.len() as u64;
                buf.clear();
            }
            if piece.is_none() {
                return Ok(());
            }
        }
    }

    /// Put a complete upload into the library, through
    /// [`MediaStore::upload_with`] and all its checks. Asked again (the answer
    /// was lost), it returns the same file. A file the checks refuse is
    /// removed; after any other failure the parts stay for another try.
    pub async fn finish(&self, owner: i64, id: &str, d: &Details) -> Result<Media> {
        let (this, id, d) = (self.clone(), id.to_string(), d.clone());
        // To its end even if the phone is gone: the next try finds it done.
        detached(async move { this.finish_now(owner, id, &d).await }).await
    }

    async fn finish_now(&self, owner: i64, id: String, d: &Details) -> Result<Media> {
        let upload_id = format!("{owner}:{id}");
        let this = self.clone();
        let (open, bytes, _claim) = blocking(move || {
            let open = this.open(owner, &id)?;
            let claim = open.claim()?;
            // Again, now that nobody else can finish it.
            let open = this.open(owner, &id)?;
            if open.done.is_some() {
                return Ok((open, Vec::new(), claim));
            }
            if open.offset < open.meta.length {
                return Err(PartialError::Incomplete {
                    offset: open.offset,
                    length: open.meta.length,
                });
            }
            let bytes = std::fs::read(open.dir.join("part")).map_err(not_found)?;
            Ok((open, bytes, claim))
        })
        .await?;
        if let Some(media) = open.done {
            return self
                .store
                .get(media)
                .await
                .map_err(MediaError::Other)?
                .ok_or(PartialError::NotFound);
        }
        let stored = self
            .store
            .upload_with(
                Upload {
                    bytes: &bytes,
                    filename: &open.meta.filename,
                    alt: &d.alt,
                    private: false,
                    uploaded_by: Some(owner),
                    upload_id: Some(&upload_id),
                },
                d,
            )
            .await;
        match stored {
            Ok(m) => {
                let (dir, media) = (open.dir, m.id);
                let noted = blocking(move || {
                    let tmp = dir.join("done.tmp");
                    std::fs::write(&tmp, media.to_string())?;
                    std::fs::rename(&tmp, dir.join("done"))?;
                    Ok(std::fs::remove_file(dir.join("part"))?)
                })
                .await;
                // The file is in the library either way.
                if let Err(e) = noted {
                    eprintln!("media: noting a finished upload: {e}");
                }
                Ok(m)
            }
            Err(e @ (MediaError::Refused(_) | MediaError::TooLarge { .. })) => {
                let _ = tokio::fs::remove_dir_all(&open.dir).await;
                Err(e.into())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Give `owner`'s upload `id` up.
    pub async fn cancel(&self, owner: i64, id: &str) -> Result<()> {
        let (this, id) = (self.clone(), id.to_string());
        blocking(move || this.open(owner, &id)?.remove()).await
    }
}

/// The library's upkeep, now (a restart) and every ten minutes: abandoned
/// uploads, orphaned folders, rights that ended, old crops, and the usage
/// index when it isn't there yet.
pub async fn sweep_forever(store: MediaStore) {
    let partials = store.partials();
    loop {
        if let Err(e) = partials.sweep().await {
            eprintln!("media: removing abandoned uploads: {e}");
        }
        match store.sweep_orphans(Duration::from_secs(3600)).await {
            Ok(0) => {}
            Ok(n) => eprintln!("media: removed {n} file folders no library row owns"),
            Err(e) => eprintln!("media: removing orphaned file folders: {e:#}"),
        }
        if let Err(e) = store.apply_rights().await {
            eprintln!("media: looking for expired rights: {e:#}");
        }
        if let Err(e) = store.sweep_crops().await {
            eprintln!("media: removing old crops: {e:#}");
        }
        match store.ensure_usage().await {
            Ok(None) => {}
            Ok(Some(n)) => println!("Media usage index: {n} use(s)."),
            Err(e) => eprintln!("media: building the usage index: {e:#}"),
        }
        tokio::time::sleep(Duration::from_secs(600)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_and_ids() {
        assert_eq!(
            filename("filetype aW1hZ2UvcG5n, filename aMOpLnBuZw==").as_deref(),
            Some("h\u{e9}.png")
        );
        for bad in [
            "",
            "filename",
            "filename ",
            "filename %%",
            "name aMOpLnBuZw==",
            "filename /w==",
        ] {
            assert_eq!(filename(bad), None, "{bad}");
        }
        assert!(is_id("0123456789abcdef0123456789abcdef"));
        for bad in [
            "",
            "..",
            ".lock",
            "0123456789ABCDEF0123456789abcdef",
            "../4567890abcdef0123456789abcdef",
        ] {
            assert!(!is_id(bad), "{bad}");
        }
    }
}
