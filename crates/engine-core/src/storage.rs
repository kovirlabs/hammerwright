//! The storage floor: disk space that site writes never use (DECISIONS.md,
//! "The storage floor", D033).
//!
//! The wall is the filesystem's: the sites' folders on a filesystem, or
//! under a quota, of their own (docs, "The storage floor"). This module is
//! the engine's backstop on every host. What a site adds (published files,
//! uploads, spooled and stored form posts, saved content) asks [`admit`]
//! first and is refused with [`StorageFull`] once the space left would go
//! below the floor. Reads, deletes, sign-ins, jobs and the control room
//! never ask, so a full site can still be read and cleaned up.
//!
//! The space left is what `statvfs` says for the folder written to. Under
//! an ext4 or XFS project quota that is the quota's, not the disk's, so the
//! same check holds there. It is asked at every write (about a microsecond)
//! and never cached: a cached figure would let a fast writer pass the floor.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::host;

/// A write refused to keep the storage floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageFull {
    /// Bytes left for an unprivileged process.
    pub free: u64,
    /// Bytes kept free.
    pub floor: u64,
}

/// What people are told; the figures are for the log.
pub const FULL_MESSAGE: &str = "The server is out of storage space for new data, so nothing was \
    saved. Pages can still be read. Please tell the site's administrator.";

impl std::fmt::Display for StorageFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "storage floor reached: {} MiB free, {} MiB are kept free ([reserve] storage in the \
             host file); nothing was written",
            self.free >> 20,
            self.floor >> 20
        )
    }
}

impl std::error::Error for StorageFull {}

/// The space of the filesystem (or project quota) a folder is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    pub free: u64,
    pub total: u64,
    pub floor: u64,
}

impl Room {
    fn admit(self, len: u64) -> Result<(), StorageFull> {
        if self.free < self.floor.saturating_add(len) {
            return Err(StorageFull {
                free: self.free,
                floor: self.floor,
            });
        }
        Ok(())
    }

    /// Whether site writes are refused now.
    pub fn is_full(self) -> bool {
        self.admit(1).is_err()
    }

    /// What sites may still write.
    pub fn headroom(self) -> u64 {
        self.free.saturating_sub(self.floor)
    }

    /// The watermark: a tenth above the floor. Below it the disk is about
    /// to refuse writes, so optional heavy work (the Site maintenance
    /// page's actions, D039) is refused, and a disk that reached the
    /// floor counts as having room again only once it is back above it.
    pub fn watermark(self) -> u64 {
        self.floor.saturating_add(self.floor / 10)
    }

    /// Whether free space is under [`Self::watermark`].
    pub fn past_watermark(self) -> bool {
        self.free < self.watermark()
    }
}

/// The floor the host file sets, read once. A wrong value is reported here
/// and by `engine doctor`, and the default applies: it must not stop a
/// site's engine, nor leave it without a floor.
fn floor_set() -> Option<u64> {
    static SET: OnceLock<Option<u64>> = OnceLock::new();
    *SET.get_or_init(|| {
        host::storage_floor_set().unwrap_or_else(|e| {
            eprintln!("warning: storage floor: {e:#} (using the default)");
            None
        })
    })
}

/// The room where `dir` is, or where it will be made. `None` where the
/// system can't say.
pub fn room(dir: &Path) -> Option<Room> {
    let at = dir.ancestors().map(|p| {
        if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        }
    });
    let (free, total) = at.into_iter().find_map(crate::control::disk_space)?;
    // Filesystems without a size of their own (some network ones) say 0.
    (total > 0).then(|| Room {
        free,
        total,
        floor: floor_set().unwrap_or_else(|| host::default_storage_floor(total)),
    })
}

/// Whether `len` more bytes may be written under `dir`.
pub fn admit(dir: &Path, len: u64) -> Result<(), StorageFull> {
    room(dir).map_or(Ok(()), |r| r.admit(len))
}

static SITE: OnceLock<PathBuf> = OnceLock::new();

/// The running site's folder, whose filesystem [`admit_data`] measures.
pub fn serve_site(site: &Path) {
    let _ = SITE.set(site.to_path_buf());
}

/// Whether a row that adds to the site's database may be written. The
/// database's own folder can't be seen from here; on a host set up as the
/// docs say it shares the sites' filesystem or quota, so the site folder is
/// the gauge. Always allowed outside `engine serve`.
pub fn admit_data() -> Result<(), StorageFull> {
    SITE.get().map_or(Ok(()), |s| admit(s, 1))
}

/// Whether `e` was caused by a full disk: the floor, or the filesystem's
/// own refusal (no space left, quota exceeded).
pub fn is_full(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.is::<StorageFull>()
            || c.downcast_ref::<std::io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
                )
            })
    })
}

/// What keeps the sites from filling the disk the host's state is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wall {
    /// The sites' folder is on a filesystem of its own.
    Filesystem,
    /// Same filesystem, with a limit on the sites' folder.
    Quota,
    /// Only the engine's check.
    EngineOnly,
}

/// The wall between `sites` and `state` (a folder of the host's own).
#[cfg(unix)]
pub fn wall(sites: &Path, state: &Path) -> Option<Wall> {
    use std::os::unix::fs::MetadataExt as _;
    let dev = |p: &Path| {
        p.ancestors()
            .find_map(|p| Some(std::fs::metadata(p).ok()?.dev()))
    };
    if dev(sites)? != dev(state)? {
        return Some(Wall::Filesystem);
    }
    // A project quota shows as a smaller filesystem (ext4, XFS).
    let (a, b) = (room(sites)?, room(state)?);
    Some(if a.total < b.total {
        Wall::Quota
    } else {
        Wall::EngineOnly
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_stop_at_the_floor() {
        let r = |free| Room {
            free,
            total: 1000,
            floor: 100,
        };
        assert!(r(200).admit(100).is_ok());
        assert!(r(200).admit(101).is_err());
        assert!(r(200).admit(u64::MAX).is_err());
        assert!(!r(101).is_full());
        assert!(r(100).is_full() && r(0).is_full());
        assert_eq!((r(150).headroom(), r(50).headroom()), (50, 0));
    }

    #[test]
    fn the_watermark_is_a_tenth_above_the_floor() {
        let r = |free| Room {
            free,
            total: 1000,
            floor: 100,
        };
        assert_eq!(r(0).watermark(), 110);
        assert!(r(109).past_watermark() && !r(109).is_full());
        assert!(!r(110).past_watermark());
    }

    #[test]
    fn a_folder_not_made_yet_is_measured_where_it_will_be() {
        let d = tempfile::tempdir().unwrap();
        let r = room(&d.path().join("a/b/c")).unwrap();
        assert_eq!(r.total, room(d.path()).unwrap().total);
        assert!(room(Path::new("not-there-yet")).is_some());
    }

    #[test]
    fn a_full_disk_is_recognised_through_context() {
        use anyhow::Context as _;
        let full = StorageFull { free: 1, floor: 2 };
        let e = Err::<(), _>(full).context("writing x").unwrap_err();
        assert!(is_full(&e));
        for code in [libc::ENOSPC, libc::EDQUOT] {
            let e = anyhow::Error::from(std::io::Error::from_raw_os_error(code)).context("y");
            assert!(is_full(&e), "{code}");
        }
        assert!(!is_full(&anyhow::anyhow!("other")));
    }
}
