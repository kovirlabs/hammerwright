//! The bucket as a [`PublishTarget`] for the publisher (`publish` mode).
//!
//! Every page goes to the bucket first and then to the local output
//! folder, which stays an exact copy of what was published: `engine serve`
//! can still serve it to whoever reaches the origin directly, and it tells
//! whether a `build` route's new bytes differ from the published ones.
//! Pages whose bytes did not change are skipped (no upload, no
//! invalidation); missing pages are never rendered on request (a CDN in
//! front of a bucket never asks the server), so `engine build` pre-renders.
//!
//! The trait is synchronous (the publisher runs on a blocking thread);
//! requests run on the runtime handle given to [`S3Target::new`].

use std::path::Path;

use anyhow::{Result, bail};
use engine_core::precompress;
use engine_core::target::{DiskTarget, FileCheck, PublishTarget, check_rel};
use reqwest::header::HeaderMap;

use crate::S3;
use crate::client::{META_SHA256, md5_hex};
use crate::paths::MEDIA_PREFIX;
use crate::sync::put_options;

pub struct S3Target {
    s3: S3,
    mirror: DiskTarget,
    rt: tokio::runtime::Handle,
}

impl S3Target {
    /// `mirror` is the site's output folder.
    pub fn new(s3: S3, mirror: DiskTarget, rt: tokio::runtime::Handle) -> Self {
        S3Target { s3, mirror, rt }
    }

    fn key(&self, rel: &Path) -> Result<(String, String)> {
        check_rel(rel)?;
        let rel: String = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("/");
        if rel.starts_with(MEDIA_PREFIX) {
            bail!("refusing to publish a page under {MEDIA_PREFIX} (the media library's keys)");
        }
        Ok((format!("{}{rel}", self.s3.cfg.prefix), rel))
    }
}

impl PublishTarget for S3Target {
    fn name(&self) -> &str {
        "s3"
    }

    /// The pre-compressed copies go up first (or stale ones are deleted),
    /// then the page, then the local mirror with the same copies.
    fn put(&self, rel: &Path, body: &[u8]) -> Result<()> {
        let (key, short) = self.key(rel)?;
        let sha = engine_core::builder::sha256_hex(body);
        let copies = precompress::encode_all(rel, body);
        if precompress::compressible(rel) {
            // Both copies always exist in the bucket (see `sync`): made
            // here when the folder keeps none for this file.
            for (e, copy) in &copies {
                let ckey = format!("{key}{}", e.suffix());
                let made;
                let c = match copy {
                    Some(c) => c,
                    None => {
                        made = e.encode(body);
                        &made
                    }
                };
                let mut opts = put_options(&self.s3, &format!("{short}{}", e.suffix()));
                opts.sha256 = Some(sha.clone());
                self.rt.block_on(self.s3.bucket.put(&ckey, c, &opts))?;
            }
        }
        let mut opts = put_options(&self.s3, &short);
        opts.sha256 = Some(sha);
        self.rt.block_on(self.s3.bucket.put(&key, body, &opts))?;
        self.mirror.put_with(rel, body, &copies)
    }

    fn delete(&self, rel: &Path) -> Result<()> {
        let (key, _) = self.key(rel)?;
        if precompress::compressible(rel) {
            for e in precompress::Encoding::ALL {
                self.rt
                    .block_on(self.s3.bucket.delete(&format!("{key}{}", e.suffix())))?;
            }
        }
        self.rt.block_on(self.s3.bucket.delete(&key))?;
        self.mirror.delete(rel)
    }

    fn exists(&self, rel: &Path) -> bool {
        self.mirror.exists(rel)
    }

    fn skip_unchanged(&self) -> bool {
        true
    }

    fn is_current(&self, rel: &Path, body: &[u8]) -> bool {
        check_rel(rel).is_ok()
            && std::fs::read(self.mirror.root().join(rel)).is_ok_and(|old| old == body)
    }

    /// From the local mirror of what was uploaded: a social card's hash is
    /// in its first bytes, so an unchanged card is neither drawn nor
    /// uploaded again.
    fn read_head(&self, rel: &Path, n: usize) -> Option<Vec<u8>> {
        use std::io::Read;
        check_rel(rel).ok()?;
        let mut f = std::fs::File::open(self.mirror.root().join(rel)).ok()?;
        let mut buf = vec![0u8; n];
        let got = f.read(&mut buf).ok()?;
        buf.truncate(got);
        Some(buf)
    }

    /// One HEAD per object (the page and its compressed copies) and the
    /// local mirror's check, never a download. The hash is the
    /// `x-amz-meta-sha256` this target writes; an object uploaded without
    /// it (by `engine build --sync`) is compared by its ETag, the MD5 of
    /// its bytes, with the mirror's bytes once those match `sha256`. An
    /// ETag that is no MD5 (a multipart or encrypted upload) can't tell.
    fn check(&self, rel: &Path, sha256: &str) -> FileCheck {
        let Ok((key, _)) = self.key(rel) else {
            return FileCheck::Unknown;
        };
        let head = |k: &str| self.rt.block_on(self.s3.bucket.head(k));
        let page = match head(&key) {
            Ok(Some(h)) => h,
            Ok(None) => return FileCheck::Missing,
            Err(_) => return FileCheck::Unknown,
        };
        let mirror = self.mirror.check(rel, sha256);
        let page_ok = match meta_sha(&page) {
            Some(h) => h == sha256,
            None => match etag_md5(&page) {
                // The mirror holds the recorded bytes: their MD5 is the
                // ETag the bucket's copy must have.
                Some(etag) if mirror == FileCheck::Intact => {
                    std::fs::read(self.mirror.root().join(rel)).is_ok_and(|b| md5_hex(&b) == etag)
                }
                Some(_) => return FileCheck::Damaged,
                None => return FileCheck::Unknown,
            },
        };
        if !page_ok {
            return FileCheck::Damaged;
        }
        if precompress::compressible(rel) {
            for e in precompress::Encoding::ALL {
                match head(&format!("{key}{}", e.suffix())) {
                    Ok(Some(h)) if meta_sha(&h).is_none_or(|x| x == sha256) => {}
                    Ok(_) => return FileCheck::Damaged,
                    Err(_) => return FileCheck::Unknown,
                }
            }
        }
        match mirror {
            FileCheck::Intact => FileCheck::Intact,
            // The bucket is right; the mirror is rewritten with it.
            _ => FileCheck::Damaged,
        }
    }

    fn render_on_miss(&self) -> bool {
        false
    }

    fn finish_batch(&self, changed_paths: &[String]) -> Result<()> {
        let sent = self.rt.block_on(self.s3.cdn.invalidate(changed_paths))?;
        if !sent.is_empty() {
            println!(
                "cdn ({}): invalidated {}",
                self.s3.cdn.provider(),
                sent.join(" ")
            );
        }
        Ok(())
    }
}

fn meta_sha(h: &HeaderMap) -> Option<&str> {
    h.get(META_SHA256).and_then(|v| v.to_str().ok())
}

/// The ETag when it is a plain MD5 (a single-part, unencrypted upload).
fn etag_md5(h: &HeaderMap) -> Option<String> {
    let e = h.get("etag")?.to_str().ok()?.trim_matches('"');
    (e.len() == 32 && e.bytes().all(|b| b.is_ascii_hexdigit())).then(|| e.to_ascii_lowercase())
}
