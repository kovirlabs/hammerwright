//! Stored media: the table rows and the files on disk.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use engine_db::{Db, Timestamp};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::process::{self, ProcessError, Ratio};
use crate::scan::{Clamd, ClamdAddr, Scanner, Verdict};
use crate::sniff::{self, Kind};
use crate::storage::{Public, PublicStorage};
use crate::{MediaConfig, sql};

/// A stored file.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Media {
    pub id: i64,
    /// File stem, e.g. `harbour-at-dawn`.
    pub name: String,
    /// `jpg`, `png`, `gif`, `webp` or `pdf`.
    pub ext: String,
    pub mime: String,
    pub original_name: String,
    pub bytes: i64,
    pub width: Option<i32>,
    pub height: Option<i32>,
    /// Widths of the resized copies.
    pub variants: Vec<u32>,
    pub sha256: String,
    pub alt: String,
    pub private: bool,
    pub uploaded_by: Option<i64>,
    pub version: i32,
    pub created_at: String,
    pub updated_at: String,
    /// Why the file is held, if it is ([`Quarantine`]). A held file is
    /// never handed out.
    pub quarantine: Option<Quarantine>,
    /// `clean` after a passing scan; the scanner's error after a failed one.
    pub scan_note: String,
    pub title: String,
    pub caption: String,
    pub credit: String,
    /// Licence or rights note, for editors only.
    pub rights_note: String,
    /// `YYYY-MM-DD`: the last day the file may be used.
    pub rights_expires: Option<String>,
    pub keywords: String,
    /// The focal point, 0 to 1 from the left and the top; none: the centre.
    pub focal_x: Option<f64>,
    pub focal_y: Option<f64>,
    /// When its public files were taken away (`[media] withdraw_expired`).
    pub withdrawn_at: Option<String>,
}

/// Why a stored file is held until a moderator (or a scan) clears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Quarantine {
    /// No scanner is configured: a person has to look first.
    Unscanned,
    /// The scanner could not decide (down, timeout, size limit).
    ScanFailed,
}

impl Quarantine {
    pub fn as_str(self) -> &'static str {
        match self {
            Quarantine::Unscanned => "unscanned",
            Quarantine::ScanFailed => "scan_failed",
        }
    }

    fn from_db(s: Option<&str>) -> Option<Self> {
        match s? {
            "unscanned" => Some(Quarantine::Unscanned),
            _ => Some(Quarantine::ScanFailed),
        }
    }
}

impl Media {
    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    pub fn kind(&self) -> Option<Kind> {
        Kind::from_ext(&self.ext)
    }

    pub fn file_name(&self) -> String {
        format!("{}.{}", self.name, self.ext)
    }

    /// File name of the copy `width` pixels wide.
    pub fn variant_file(&self, width: u32) -> String {
        let ext = self
            .kind()
            .map(|k| process::variant_kind(k).ext())
            .unwrap_or("bin");
        format!("{}-{width}.{ext}", self.name)
    }

    /// File name of the copy cropped to `ratio` around `focal`, `width` wide.
    /// A moved focal point gives a new name: files never change.
    pub fn crop_file(&self, ratio: &str, focal: &str, width: u32) -> String {
        let ext = self
            .kind()
            .map(|k| process::variant_kind(k).ext())
            .unwrap_or("bin");
        format!("{}-{ratio}-{focal}-{width}.{ext}", self.name)
    }

    /// Whether `/media/` serves it.
    pub fn is_public(&self) -> bool {
        !self.private && self.withdrawn_at.is_none()
    }

    /// Public URL (`None` for private and withdrawn files).
    pub fn url(&self) -> Option<String> {
        self.is_public()
            .then(|| format!("/media/{}/{}", self.id, self.file_name()))
    }

    pub fn variant_url(&self, width: u32) -> Option<String> {
        self.is_public()
            .then(|| format!("/media/{}/{}", self.id, self.variant_file(width)))
    }

    /// `srcset` for `<img>`: every copy plus the original.
    pub fn srcset(&self) -> Option<String> {
        if !self.is_public() || !self.is_image() {
            return None;
        }
        let mut parts: Vec<String> = self
            .variants
            .iter()
            .filter_map(|w| Some(format!("{} {w}w", self.variant_url(*w)?)))
            .collect();
        if let (Some(u), Some(w)) = (self.url(), self.width) {
            parts.push(format!("{u} {w}w"));
        }
        Some(parts.join(", "))
    }
}

/// `(width, height)` of each copy, smallest first.
pub type Sizes = Vec<(u32, u32)>;

/// Aspect ratios one file may be cropped to.
const MAX_RATIOS: i64 = 24;

/// The copies of an image in one aspect ratio.
#[derive(Debug, Clone, PartialEq)]
pub struct Crop {
    pub ratio: String,
    pub focal: String,
    pub sizes: Sizes,
}

/// What to store.
#[derive(Debug, Clone, Copy)]
pub struct Upload<'a> {
    pub bytes: &'a [u8],
    /// The name the sender gave (only used to make a readable file name).
    pub filename: &'a str,
    pub alt: &'a str,
    /// Private files (form attachments) are never served at `/media/`.
    pub private: bool,
    pub uploaded_by: Option<i64>,
    /// A resumable upload's id: the library takes each such upload once,
    /// and a repeated store of the same id returns the file already there.
    pub upload_id: Option<&'a str>,
}

/// Why an upload or change was refused.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("the file is larger than {max_mb} MB")]
    TooLarge { max_mb: u64 },
    #[error("{0}")]
    Refused(String),
    /// Not refused for what it is: the same file may pass later.
    #[error("{0}")]
    Later(String),
    #[error("{0}")]
    Invalid(String),
    #[error("this file was changed by someone else (version {expected} edited, now {current})")]
    Conflict { expected: i32, current: i32 },
    #[error("no such file")]
    NotFound,
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl From<sqlx::Error> for MediaError {
    fn from(e: sqlx::Error) -> Self {
        MediaError::Other(e.into())
    }
}

impl From<std::io::Error> for MediaError {
    fn from(e: std::io::Error) -> Self {
        MediaError::Other(e.into())
    }
}

#[derive(sqlx::FromRow)]
pub(crate) struct Row {
    id: i64,
    name: String,
    ext: String,
    mime: String,
    original_name: String,
    bytes: i64,
    width: Option<i32>,
    height: Option<i32>,
    variants: sqlx::types::Json<Vec<u32>>,
    sha256: String,
    alt: String,
    private: bool,
    uploaded_by: Option<i64>,
    version: i32,
    created_at: Timestamp,
    updated_at: Timestamp,
    quarantine: Option<String>,
    scan_note: String,
    title: String,
    caption: String,
    credit: String,
    rights_note: String,
    rights_expires: Option<String>,
    keywords: String,
    focal_x: Option<f64>,
    focal_y: Option<f64>,
    withdrawn_at: Option<Timestamp>,
}

impl From<Row> for Media {
    fn from(r: Row) -> Media {
        Media {
            id: r.id,
            name: r.name,
            ext: r.ext,
            mime: r.mime,
            original_name: r.original_name,
            bytes: r.bytes,
            width: r.width,
            height: r.height,
            variants: r.variants.0,
            sha256: r.sha256,
            alt: r.alt,
            private: r.private,
            uploaded_by: r.uploaded_by,
            version: r.version,
            created_at: r.created_at.iso(),
            updated_at: r.updated_at.iso(),
            quarantine: Quarantine::from_db(r.quarantine.as_deref()),
            scan_note: r.scan_note,
            title: r.title,
            caption: r.caption,
            credit: r.credit,
            rights_note: r.rights_note,
            rights_expires: r.rights_expires,
            keywords: r.keywords,
            focal_x: r.focal_x,
            focal_y: r.focal_y,
            withdrawn_at: r.withdrawn_at.map(|t| t.iso()),
        }
    }
}

/// A file stem from an uploaded name: lowercase ASCII letters and digits in
/// words joined by `-`, at most 60 characters; `file` if nothing is left.
pub fn safe_stem(filename: &str) -> String {
    // Only the last path segment, without its extension.
    let base = filename.rsplit(['/', '\\']).next().unwrap_or("");
    let stem = match base.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => base,
    };
    let mut out = String::new();
    let mut dash = false;
    for c in stem.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(c);
            if out.len() >= 60 {
                break;
            }
        } else {
            dash = true;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "file".into() } else { out }
}

/// The media library of one site. Cheap to clone.
#[derive(Clone, Debug)]
pub struct MediaStore {
    pub(crate) db: Db,
    pub(crate) cfg: Arc<MediaConfig>,
    pub(crate) dir: PathBuf,
    pub(crate) public: Public,
    scanner: Option<Arc<dyn Scanner>>,
    /// The key that signs user-content links (from the site key).
    uc_key: Option<Arc<[u8; 32]>>,
    /// Which content fields refer to files ([`crate::usage`]).
    pub(crate) usage: Option<Arc<crate::usage::Layout>>,
}

impl MediaStore {
    /// `dir` is the media folder (`MediaConfig::dir_for(site)`).
    /// With `[media] clamav`, uploads are scanned by that daemon.
    pub fn new(db: Db, cfg: MediaConfig, dir: PathBuf) -> Self {
        let scanner = cfg
            .clamav
            .as_deref()
            .and_then(|a| ClamdAddr::parse(a).ok())
            .map(|a| Arc::new(Clamd::new(a)) as Arc<dyn Scanner>);
        MediaStore {
            db,
            cfg: Arc::new(cfg),
            dir,
            public: Public::default(),
            scanner,
            uc_key: None,
            usage: None,
        }
    }

    /// Scan uploads with `scanner` (tests, other scanners).
    pub fn with_scanner(mut self, scanner: Arc<dyn Scanner>) -> Self {
        self.scanner = Some(scanner);
        self
    }

    /// Hand visitors' files out from `[media] user_content_url`, with
    /// links signed by `key`.
    pub fn with_user_content_key(mut self, key: [u8; 32]) -> Self {
        self.uc_key = Some(Arc::new(key));
        self
    }

    /// The user-content origin and its link key, when both are set.
    pub fn user_content(&self) -> Option<(&str, &[u8; 32])> {
        Some((
            self.cfg.user_content_url.as_deref()?.trim_end_matches('/'),
            self.uc_key.as_deref()?,
        ))
    }

    /// A short-lived link to private file `m` on the user-content origin.
    pub fn user_content_link(&self, m: &Media) -> Option<String> {
        let (url, key) = self.user_content()?;
        let now = Timestamp::now().unix();
        Some(format!(
            "{url}{}{}/{}?{}",
            engine_core::usercontent::PREFIX,
            m.id,
            m.file_name(),
            engine_core::usercontent::sign(key, m.id, now)
        ))
    }

    pub fn scans(&self) -> bool {
        self.scanner.is_some()
    }

    /// Also keep public files in `storage` (the `s3` feature's bucket).
    pub fn with_public_storage(mut self, storage: Arc<dyn PublicStorage>) -> Self {
        self.public = Public(Some(storage));
        self
    }

    pub fn public_storage(&self) -> Option<&Arc<dyn PublicStorage>> {
        self.public.0.as_ref()
    }

    /// `(rel, mime)` of a file and its copies, `rel` being `<id>/<file>`.
    fn files_of(m: &Media) -> Vec<(String, &'static str)> {
        let kind = m.kind();
        let mut v = vec![(
            format!("{}/{}", m.id, m.file_name()),
            kind.map(|k| k.mime()).unwrap_or("application/octet-stream"),
        )];
        for w in &m.variants {
            v.push((
                format!("{}/{}", m.id, m.variant_file(*w)),
                kind.map(|k| process::variant_kind(k).mime())
                    .unwrap_or("application/octet-stream"),
            ));
        }
        v
    }

    /// Copy a public file and its copies to the public storage; on failure
    /// remove what was copied.
    async fn copy_public(&self, m: &Media, p: &process::Processed) -> anyhow::Result<()> {
        let Some(st) = self.public.0.as_ref().filter(|_| !m.private) else {
            return Ok(());
        };
        let files = Self::files_of(m);
        let mut bodies: Vec<&[u8]> = vec![&p.original];
        bodies.extend(p.variants.iter().map(|(_, d)| d.as_slice()));
        let mut done: Vec<String> = Vec::new();
        for ((rel, mime), body) in files.iter().zip(bodies) {
            if let Err(e) = st.put(rel, body, mime).await {
                for r in &done {
                    let _ = st.delete(r).await;
                }
                return Err(e.context(format!("copying media to {}", st.describe())));
            }
            done.push(rel.clone());
        }
        Ok(())
    }

    /// [`Self::files_of`] and the cropped copies made so far.
    pub(crate) async fn files_with_crops(
        ex: impl engine_db::Exec,
        m: &Media,
    ) -> anyhow::Result<Vec<(String, &'static str)>> {
        let mut v = Self::files_of(m);
        let mime = m
            .kind()
            .map(|k| process::variant_kind(k).mime())
            .unwrap_or("application/octet-stream");
        let crops: Vec<(String, String, sqlx::types::Json<Sizes>)> =
            sql::CROPS.bind(m.id).fetch_all(ex).await?;
        for (ratio, focal, sizes) in crops {
            for (w, _) in sizes.0 {
                v.push((format!("{}/{}", m.id, m.crop_file(&ratio, &focal, w)), mime));
            }
        }
        Ok(v)
    }

    pub(crate) async fn crop_sizes(
        &self,
        id: i64,
        ratio: &str,
        focal: &str,
    ) -> anyhow::Result<Option<Sizes>> {
        let v: Option<(sqlx::types::Json<Sizes>,)> = sql::CROP
            .bind(id)
            .bind(ratio)
            .bind(focal)
            .fetch_optional(&self.db)
            .await?;
        Ok(v.map(|v| v.0.0))
    }

    /// The copies of image `m` cropped to `ratio` around its focal point,
    /// made and stored when they are asked for the first time. `None` for
    /// what can't be cropped (a PDF, a private or withdrawn file).
    pub async fn crop(&self, m: &Media, ratio: Ratio) -> anyhow::Result<Option<Crop>> {
        if !m.is_public() || !m.is_image() {
            return Ok(None);
        }
        let Some(kind) = m.kind() else {
            return Ok(None);
        };
        let (name, focal) = (ratio.to_string(), process::focal_key(m.focal()));
        let crop = |sizes: Sizes| {
            Some(Crop {
                ratio: name.clone(),
                focal: focal.clone(),
                sizes,
            })
        };
        if let Some(s) = self.crop_sizes(m.id, &name, &focal).await? {
            return Ok(crop(s));
        }
        // One at a time: each holds a whole decoded image. Not the
        // background slots, which the render asking for this may hold.
        static ONE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let _one = ONE.acquire().await?;
        if let Some(s) = self.crop_sizes(m.id, &name, &focal).await? {
            return Ok(crop(s));
        }
        // Ratios come from templates; this bounds one that passes on
        // whatever a visitor sends.
        let ratios: i64 = sql::CROP_COUNT
            .bind(m.id)
            .bind(name.as_str())
            .scalar(&self.db)
            .await?;
        if ratios >= MAX_RATIOS {
            anyhow::bail!("#{} already has crops of {MAX_RATIOS} aspect ratios", m.id);
        }
        let bytes = tokio::fs::read(self.path(m)).await?;
        engine_core::storage::admit(&self.dir, bytes.len() as u64)?;
        let (cfg, at) = (self.cfg.clone(), m.focal());
        let made = tokio::task::spawn_blocking(move || {
            engine_core::background::lower_this_thread();
            process::crop(&bytes, kind, ratio, at, &cfg)
        });
        let made = made.await??;
        let sizes: Sizes = made.iter().map(|c| (c.width, c.height)).collect();
        // The row's lock keeps another node, a withdrawal or a deletion
        // from moving the folder meanwhile.
        let mut tx = self.db.begin().await?;
        let now: Option<Row> = sql::GET_LOCKED.bind(m.id).fetch_optional(&mut tx).await?;
        if !now.map(Media::from).is_some_and(|n| n.is_public()) {
            return Ok(None);
        }
        let mime = process::variant_kind(kind).mime();
        for c in &made {
            let file = m.crop_file(&name, &focal, c.width);
            write_one(&self.folder(m), &file, &c.bytes).await?;
            if let Some(st) = &self.public.0 {
                st.put(&format!("{}/{file}", m.id), &c.bytes, mime).await?;
            }
        }
        sql::CROP_INSERT
            .bind(m.id)
            .bind(name.as_str())
            .bind(focal.as_str())
            .bind(serde_json::json!(sizes))
            .bind(Timestamp::now())
            .execute(&mut tx)
            .await?;
        tx.commit().await?;
        Ok(crop(sizes))
    }

    pub fn config(&self) -> &MediaConfig {
        &self.cfg
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The media folder.
    pub(crate) fn root(&self) -> &Path {
        &self.dir
    }

    /// Folder of public files (what `/media/` serves).
    pub fn public_dir(&self) -> PathBuf {
        self.dir.join("public")
    }

    /// Folder of files whose rights ended (`[media] withdraw_expired`).
    pub fn withdrawn_dir(&self) -> PathBuf {
        self.dir.join("withdrawn")
    }

    /// Folder holding a file and its copies.
    pub fn folder(&self, m: &Media) -> PathBuf {
        let side = match (m.private, m.withdrawn_at.is_some()) {
            (true, _) => "private",
            (false, true) => "withdrawn",
            (false, false) => "public",
        };
        self.dir.join(side).join(m.id.to_string())
    }

    /// Path of the original on disk.
    pub fn path(&self, m: &Media) -> PathBuf {
        self.folder(m).join(m.file_name())
    }

    /// Check, clean and store an upload.
    pub async fn upload(&self, up: Upload<'_>) -> Result<Media, MediaError> {
        if up.bytes.len() as u64 > self.cfg.max_bytes() {
            return Err(MediaError::TooLarge {
                max_mb: self.cfg.max_mb,
            });
        }
        // Before the scan and the resizing, which would be for nothing. The
        // original and its copies together are taken as twice the upload.
        engine_core::storage::admit(&self.dir, 2 * up.bytes.len() as u64)
            .map_err(|e| MediaError::Other(anyhow::Error::from(e).context("upload not stored")))?;
        if let Some(m) = self.by_upload_id(up.upload_id).await? {
            return Ok(m);
        }
        let kind = sniff::sniff(up.bytes).map_err(|r| MediaError::Refused(r.to_string()))?;
        if up.alt.chars().count() > 500 {
            return Err(MediaError::Invalid(
                "the description is longer than 500 characters".into(),
            ));
        }
        // The scan sees the bytes as sent, before anything decodes them.
        // An editor's upload is refused unless proven clean; a visitor's
        // (private) one is stored but held until a scan or a moderator
        // clears it.
        let (quarantine, scan_note) = match &self.scanner {
            None if up.private => (Some(Quarantine::Unscanned), String::new()),
            None => (None, String::new()),
            Some(sc) => match sc.scan(up.bytes).await {
                Ok(Verdict::Clean) => (None, "clean".to_string()),
                Ok(Verdict::Infected(sig)) => {
                    eprintln!("media: upload refused by the malware scan: {sig}");
                    return Err(MediaError::Refused(
                        "the file was refused by the malware scan".into(),
                    ));
                }
                Err(e) if up.private => {
                    eprintln!("media: scan failed, upload held: {e}");
                    let note: String = e.chars().take(300).collect();
                    (Some(Quarantine::ScanFailed), note)
                }
                Err(e) => {
                    eprintln!("media: scan failed, upload refused: {e}");
                    return Err(MediaError::Later(
                        "the malware scan could not check the file; try again in a few minutes"
                            .into(),
                    ));
                }
            },
        };
        let bytes = up.bytes.to_vec();
        let cfg = self.cfg.clone();
        // Decoding and resizing is heavy: a background thread (lower
        // priority, a limited number at once) so it cannot starve serving.
        let p = engine_core::background::run(move || process::process(&bytes, kind, &cfg))
            .await
            .map_err(|e| MediaError::Other(e.into()))?
            .map_err(|e: ProcessError| MediaError::Refused(e.to_string()))?;
        let name = safe_stem(up.filename);
        let original_name: String = up
            .filename
            .chars()
            .filter(|c| !c.is_control())
            .take(255)
            .collect();
        let sha = format!("{:x}", Sha256::digest(&p.original));
        let widths: Vec<u32> = p.variants.iter().map(|v| v.0).collect();
        let mut tx = self.db.begin().await?;
        let id: Option<i64> = sql::INSERT
            .bind(name.as_str())
            .bind(kind.ext())
            .bind(kind.mime())
            .bind(original_name.as_str())
            .bind(p.original.len() as i64)
            .bind(p.width.map(|w| w as i32))
            .bind(p.height.map(|h| h as i32))
            .bind(serde_json::json!(widths))
            .bind(sha.as_str())
            .bind(up.alt.trim())
            .bind(up.private)
            .bind(up.uploaded_by)
            .bind(Timestamp::now())
            .bind(quarantine.map(Quarantine::as_str))
            .bind(scan_note.as_str())
            .bind(up.upload_id)
            .scalar_opt(&mut tx)
            .await?;
        // Another finish of the same upload got there first.
        let Some(id) = id else {
            drop(tx);
            return self
                .by_upload_id(up.upload_id)
                .await?
                .ok_or(MediaError::NotFound);
        };
        let probe = Media {
            id,
            name: name.clone(),
            ext: kind.ext().into(),
            mime: kind.mime().into(),
            variants: widths.clone(),
            private: up.private,
            quarantine,
            ..Default::default()
        };
        let folder = self.folder(&probe);
        let written = write_files(&folder, &probe, &p).await;
        if let Err(e) = written {
            let _ = tokio::fs::remove_dir_all(&folder).await;
            return Err(e.into());
        }
        if let Err(e) = self.copy_public(&probe, &p).await {
            let _ = tokio::fs::remove_dir_all(&folder).await;
            return Err(e.into());
        }
        if let Err(e) = tx.commit().await {
            let _ = tokio::fs::remove_dir_all(&folder).await;
            if let Some(st) = self.public.0.as_ref().filter(|_| !up.private) {
                for (rel, _) in Self::files_of(&probe) {
                    let _ = st.delete(&rel).await;
                }
            }
            return Err(e.into());
        }
        self.get(id).await?.ok_or(MediaError::NotFound)
    }

    /// The file a resumable upload already put into the library.
    async fn by_upload_id(&self, upload_id: Option<&str>) -> Result<Option<Media>, MediaError> {
        let Some(uid) = upload_id else {
            return Ok(None);
        };
        match sql::BY_UPLOAD_ID
            .bind(uid)
            .scalar_opt::<i64>(&self.db)
            .await?
        {
            Some(id) => Ok(self.get(id).await?),
            None => Ok(None),
        }
    }

    /// Remove file folders no row owns: what a crash between writing a
    /// file and committing its row (or between deleting a row and its
    /// folder) leaves behind. Only folders older than `min_age` are looked
    /// at, so an upload still on its way to the commit is never touched.
    /// Returns how many were removed.
    pub async fn sweep_orphans(&self, min_age: std::time::Duration) -> anyhow::Result<usize> {
        let dir = self.dir.clone();
        let candidates = tokio::task::spawn_blocking(move || {
            let mut found: Vec<(i64, PathBuf)> = Vec::new();
            let now = std::time::SystemTime::now();
            for side in ["public", "private", "withdrawn"] {
                let rd = match std::fs::read_dir(dir.join(side)) {
                    Ok(rd) => rd,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                for entry in rd {
                    let entry = entry?;
                    let Some(id) = entry
                        .file_name()
                        .to_str()
                        .and_then(|n| n.parse::<i64>().ok())
                    else {
                        continue;
                    };
                    let meta = entry.metadata()?;
                    let old = meta
                        .modified()
                        .ok()
                        .and_then(|t| now.duration_since(t).ok())
                        .is_some_and(|age| age >= min_age);
                    if meta.is_dir() && old {
                        found.push((id, entry.path()));
                    }
                }
            }
            Ok(found)
        })
        .await??;
        let mut removed = 0;
        for batch in candidates.chunks(500) {
            let ids: Vec<i64> = batch.iter().map(|(id, _)| *id).collect();
            let present: std::collections::HashSet<i64> = sql::PRESENT
                .bind(ids)
                .scalars::<i64>(&self.db)
                .await?
                .into_iter()
                .collect();
            for (id, path) in batch {
                if !present.contains(id) {
                    tokio::fs::remove_dir_all(path).await?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    pub async fn get(&self, id: i64) -> anyhow::Result<Option<Media>> {
        let row: Option<Row> = sql::GET.bind(id).fetch_optional(&self.db).await?;
        Ok(row.map(Into::into))
    }

    /// Newest first. `family` filters (`image` or `pdf`).
    pub async fn list(
        &self,
        private: bool,
        family: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> anyhow::Result<Vec<Media>> {
        let rows: Vec<Row> = sql::LIST
            .bind(private)
            .bind(family_pattern(family))
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.db)
            .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn count(&self, private: bool, family: Option<&str>) -> anyhow::Result<i64> {
        Ok(sql::COUNT
            .bind(private)
            .bind(family_pattern(family))
            .scalar(&self.db)
            .await?)
    }

    /// Change the description of a file read at `expected` version.
    /// Files held in quarantine, newest first.
    pub async fn quarantined(&self, limit: i64) -> anyhow::Result<Vec<Media>> {
        let rows: Vec<Row> = sql::QUARANTINED.bind(limit).fetch_all(&self.db).await?;
        Ok(rows.into_iter().map(Media::from).collect())
    }

    pub async fn quarantined_count(&self) -> anyhow::Result<i64> {
        Ok(sql::QUARANTINED_COUNT.q().scalar(&self.db).await?)
    }

    /// A moderator releases a held file. `false` if it was not held.
    pub async fn release(&self, id: i64, by: Option<i64>) -> anyhow::Result<bool> {
        let v: Option<i32> = sql::RELEASE
            .bind(id)
            .bind(by)
            .bind(Timestamp::now())
            .scalar_opt(&self.db)
            .await?;
        Ok(v.is_some())
    }

    /// [`MediaStore::set_details`] of the description alone.
    pub async fn set_alt(&self, id: i64, expected: i32, alt: &str) -> Result<Media, MediaError> {
        let m = self.get(id).await?.ok_or(MediaError::NotFound)?;
        let d = crate::Details {
            alt: alt.to_string(),
            ..crate::Details::of(&m)
        };
        self.set_details(id, expected, &d).await
    }

    /// Delete a file read at `expected` version, with its copies.
    pub async fn delete(&self, id: i64, expected: i32) -> Result<(), MediaError> {
        let m = self.get(id).await?.ok_or(MediaError::NotFound)?;
        let files = Self::files_with_crops(&self.db, &m).await?;
        let n = sql::DELETE
            .bind(id)
            .bind(expected)
            .execute(&self.db)
            .await?;
        if n != 1 {
            return Err(self.problem(id, expected).await?);
        }
        if let Err(e) = tokio::fs::remove_dir_all(self.folder(&m)).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("media: could not remove the files of #{id}: {e}");
        }
        if let Some(st) = self.public.0.as_ref().filter(|_| !m.private) {
            for (rel, _) in files {
                if let Err(e) = st.delete(&rel).await {
                    eprintln!(
                        "media: could not remove {rel} from {}: {e:#}",
                        st.describe()
                    );
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn problem(&self, id: i64, expected: i32) -> anyhow::Result<MediaError> {
        let current: Option<i32> = sql::VERSION.bind(id).scalar_opt(&self.db).await?;
        Ok(match current {
            Some(current) => MediaError::Conflict { expected, current },
            None => MediaError::NotFound,
        })
    }

    /// Read a private file (for the admin).
    pub async fn read(&self, m: &Media) -> std::io::Result<Vec<u8>> {
        tokio::fs::read(self.path(m)).await
    }
}

fn family_pattern(family: Option<&str>) -> Option<String> {
    match family {
        Some("image") => Some("image/%".into()),
        Some("pdf") => Some("application/pdf".into()),
        _ => None,
    }
}

async fn write_one(folder: &Path, file: &str, data: &[u8]) -> std::io::Result<()> {
    let tmp = folder.join(format!(".{file}.tmp"));
    tokio::fs::write(&tmp, data).await?;
    tokio::fs::rename(&tmp, folder.join(file)).await
}

async fn write_files(folder: &Path, m: &Media, p: &process::Processed) -> std::io::Result<()> {
    tokio::fs::create_dir_all(folder).await?;
    write_one(folder, &m.file_name(), &p.original).await?;
    for (w, data) in &p.variants {
        write_one(folder, &m.variant_file(*w), data).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_are_safe() {
        assert_eq!(safe_stem("Harbour at Dawn.JPG"), "harbour-at-dawn");
        assert_eq!(safe_stem("../../etc/passwd"), "passwd");
        assert_eq!(safe_stem("..\\..\\boot.ini"), "boot");
        assert_eq!(safe_stem("photo.php.jpg"), "photo-php");
        assert_eq!(safe_stem("<script>.png"), "script");
        assert_eq!(safe_stem(".htaccess"), "htaccess");
        assert_eq!(safe_stem("日本.png"), "file");
        assert_eq!(safe_stem(""), "file");
        assert!(safe_stem(&"a".repeat(500)).len() <= 60);
    }
}
