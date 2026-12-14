//! Published output in generations, switched by one link.
//!
//! The output folder (`public/`) is a symbolic link to one generation
//! folder, `.public.gen/<n>/`, next to it. A build writes a new generation
//! and then renames a new link over the old one: `rename(2)` replaces the
//! link in one step, on a local disk and on a shared folder alike, so a
//! reader on any node opens either the whole old generation or the whole
//! new one. The link's target is relative (`.public.gen/<n>`), so nodes
//! that mount a shared folder at different paths agree on it.
//!
//! Every node serves whatever generation it finds ([`Root`]): it resolves
//! the link at most once a second (a cheap stat) and at once when the
//! leader's NOTIFY says the link moved ([`changed`]). It never restarts
//! for a new generation. Old generations are kept for a few swaps
//! ([`keep`]), so a node whose view is a second old still serves a
//! complete one, then cleared; past the disk watermark only the previous
//! one is kept.
//!
//! Incremental publishes between builds write single files into the
//! current generation, each replaced by rename ([`crate::target`]); files
//! a build did not change are hard links into the previous generation, so
//! a generation costs disk only for what changed.
//!
//! An output folder from before generations (a plain directory) becomes
//! the first generation at the next build.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

/// How often a node checks the link without being told.
pub const CHECK_EVERY: Duration = Duration::from_secs(1);
/// The payload of the NOTIFY (on the realtime channel) that tells every
/// node the link moved.
pub const NOTIFY_PAYLOAD: &str = "!generation";
/// Generations kept by default (the current one included).
pub const KEEP_DEFAULT: usize = 3;

/// Bumped by [`changed`]: every [`Root`] of this process checks its link
/// at its next use.
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// The link moved (the leader's NOTIFY, or this process swapped it).
pub fn changed() {
    EPOCH.fetch_add(1, Ordering::Release);
}

/// The folder holding the generations of `output`: `.public.gen` beside it.
pub fn store(output: &Path) -> PathBuf {
    let name = output
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "public".into());
    output.with_file_name(format!(".{name}.gen"))
}

/// Generations kept: `ENGINE_KEEP_GENERATIONS` (at least 2: the current
/// one and the one a node may still be serving), default 3.
pub fn keep() -> usize {
    std::env::var("ENGINE_KEEP_GENERATIONS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(KEEP_DEFAULT)
        .max(2)
}

/// The generation number `output` links to, if it is a generation link.
pub fn current(output: &Path) -> Option<u64> {
    let target = std::fs::read_link(output).ok()?;
    target.file_name()?.to_str()?.parse().ok()
}

/// The generation numbers in the store, oldest first.
fn numbers(store: &Path) -> Vec<u64> {
    let mut v: Vec<u64> = std::fs::read_dir(store)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    v.sort_unstable();
    v
}

/// Move the finished build in `staging` in as the next generation of
/// `output` and switch the link to it in one rename. A plain output folder
/// from before generations becomes a generation first. The caller has
/// checked that `output` may be replaced. Returns the new generation's
/// folder.
pub fn swap_in(staging: &Path, output: &Path) -> Result<PathBuf> {
    // The store folder and the link are new entries: the floor refuses
    // them before anything moves, so a full disk leaves the published
    // generation as it is (D033).
    crate::storage::admit(output, 1)?;
    let store = store(output);
    std::fs::create_dir_all(&store).with_context(|| format!("creating {}", store.display()))?;
    let store_name = store.file_name().expect("store has a name").to_owned();
    let mut next = numbers(&store)
        .last()
        .copied()
        .unwrap_or(0)
        .max(current(output).unwrap_or(0))
        + 1;
    let meta = std::fs::symlink_metadata(output).ok();
    let legacy = meta.as_ref().is_some_and(|m| m.is_dir());
    let gen_dir = |n: u64| store.join(n.to_string());
    if legacy {
        // Readers see the old folder until the link replaces it a moment
        // later (once, at the first build with generations).
        std::fs::rename(output, gen_dir(next))
            .with_context(|| format!("moving {} into {}", output.display(), store.display()))?;
        next += 1;
    }
    let dest = gen_dir(next);
    if dest.exists() {
        std::fs::remove_dir_all(&dest)?;
    }
    std::fs::rename(staging, &dest)
        .with_context(|| format!("moving build into {}", dest.display()))?;
    let link_tmp = output.with_file_name(format!(
        "{}.link",
        store.file_name().unwrap().to_string_lossy()
    ));
    let _ = std::fs::remove_file(&link_tmp);
    let rel = Path::new(&store_name).join(next.to_string());
    #[cfg(unix)]
    std::os::unix::fs::symlink(&rel, &link_tmp)
        .with_context(|| format!("linking {}", link_tmp.display()))?;
    #[cfg(not(unix))]
    anyhow::bail!("generations need symbolic links (unix)");
    std::fs::rename(&link_tmp, output)
        .with_context(|| format!("switching {} to generation {next}", output.display()))?;
    changed();
    prune(output);
    Ok(dest)
}

/// Clear generations beyond [`keep`], oldest first; past the disk
/// watermark keep only the current one and the one before it. The
/// current generation is never removed.
pub fn prune(output: &Path) -> Vec<u64> {
    let store = store(output);
    let mut keep = keep();
    if crate::storage::room(&store).is_some_and(|r| r.past_watermark()) {
        keep = 2;
    }
    let cur = current(output);
    let all = numbers(&store);
    let mut removed = Vec::new();
    if all.len() <= keep {
        return removed;
    }
    for n in &all[..all.len() - keep] {
        if Some(*n) == cur {
            continue;
        }
        if std::fs::remove_dir_all(store.join(n.to_string())).is_ok() {
            removed.push(*n);
        }
    }
    removed
}

fn clock() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// A served output folder: the generation its link points to, followed as
/// the link moves. Cheap to clone.
#[derive(Clone)]
pub struct Root(Arc<Inner>);

struct Inner {
    /// The output path as given (the link), with a canonical parent.
    link: PathBuf,
    /// The store of generations (canonical), to strip any generation.
    store: PathBuf,
    dir: RwLock<Arc<PathBuf>>,
    checked: AtomicU64,
    epoch: AtomicU64,
}

impl Root {
    /// Follow `output` (a generation link or a plain folder).
    pub fn new(output: &Path) -> std::io::Result<Root> {
        let dir = output.canonicalize()?;
        let link = match (output.parent(), output.file_name()) {
            (Some(p), Some(n)) if !p.as_os_str().is_empty() => p.canonicalize()?.join(n),
            _ => output.to_path_buf(),
        };
        Ok(Root(Arc::new(Inner {
            store: store(&link),
            link,
            dir: RwLock::new(Arc::new(dir)),
            checked: AtomicU64::new(clock()),
            epoch: AtomicU64::new(EPOCH.load(Ordering::Acquire)),
        })))
    }

    /// The output path (the link): for files that should follow it.
    pub fn link(&self) -> &Path {
        &self.0.link
    }

    /// The canonical folder of the generation to serve now.
    pub fn dir(&self) -> Arc<PathBuf> {
        let i = &self.0;
        let now = clock();
        let epoch = EPOCH.load(Ordering::Acquire);
        if epoch != i.epoch.load(Ordering::Relaxed)
            || now.wrapping_sub(i.checked.load(Ordering::Relaxed)) >= CHECK_EVERY.as_millis() as u64
        {
            i.checked.store(now, Ordering::Relaxed);
            i.epoch.store(epoch, Ordering::Relaxed);
            // A failed lookup (the link being replaced on an old kernel's
            // shared folder) keeps the last generation.
            if let Ok(d) = i.link.canonicalize() {
                let mut cur = i.dir.write().unwrap_or_else(|e| e.into_inner());
                if **cur != d {
                    *cur = Arc::new(d);
                }
                return cur.clone();
            }
        }
        i.dir.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `path` relative to the generation it lies in (the current one or an
    /// older one a request started on), or `path` itself.
    pub fn rel<'a>(&self, path: &'a Path) -> &'a Path {
        if let Ok(r) = path.strip_prefix(&**self.dir()) {
            return r;
        }
        if let Ok(r) = path.strip_prefix(&self.0.store) {
            let mut c = r.components();
            c.next();
            return c.as_path();
        }
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(d: &Path, page: &str) -> PathBuf {
        let staging = d.join(".public.staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("index.html"), page).unwrap();
        swap_in(&staging, &d.join("public")).unwrap()
    }

    #[test]
    fn the_link_moves_in_one_step_and_old_generations_are_cleared() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("public");
        // A folder from before generations becomes generation 1.
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("index.html"), "old").unwrap();
        let root = Root::new(&out).unwrap();
        build(d.path(), "a");
        assert_eq!(current(&out), Some(2));
        assert_eq!(
            std::fs::read_link(&out).unwrap(),
            Path::new(".public.gen/2")
        );
        assert_eq!(
            std::fs::read_to_string(out.join("index.html")).unwrap(),
            "a"
        );
        // The swap in this process is seen at once.
        assert!(root.dir().ends_with(".public.gen/2"), "{:?}", root.dir());
        for p in ["b", "c", "d"] {
            build(d.path(), p);
        }
        assert_eq!(current(&out), Some(5));
        assert_eq!(numbers(&store(&out)), vec![3, 4, 5]);
        let f = root.dir().join("index.html");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "d");
        assert_eq!(root.rel(&f), Path::new("index.html"));
        let old = store(&out).canonicalize().unwrap().join("3/a/b.html");
        assert_eq!(root.rel(&old), Path::new("a/b.html"));
    }

    #[test]
    fn another_process_swap_is_seen_within_a_second() {
        let d = tempfile::tempdir().unwrap();
        build(d.path(), "a");
        let root = Root::new(&d.path().join("public")).unwrap();
        let before = root.dir();
        // As another node would: no `changed()` in this process.
        build(d.path(), "b");
        root.0
            .epoch
            .store(EPOCH.load(Ordering::Acquire), Ordering::Relaxed);
        root.0.checked.store(clock(), Ordering::Relaxed);
        assert_eq!(root.dir(), before, "no check before the second is up");
        root.0.checked.store(
            clock().wrapping_sub(CHECK_EVERY.as_millis() as u64),
            Ordering::Relaxed,
        );
        assert_ne!(root.dir(), before);
    }
}
