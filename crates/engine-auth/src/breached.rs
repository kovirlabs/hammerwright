//! Breached-password refusal against a list kept on this machine.
//!
//! No password, hash or hash prefix ever leaves the server: the list is
//! downloaded once by the operator (see the docs, "Breached passwords")
//! and turned into a compact file by `engine user breached-import`:
//!
//! ```text
//! "HWBREACH" (8 bytes) | entries: u64 BE | entries × u64 BE, sorted
//! ```
//!
//! Each entry is the first 8 bytes of a password's SHA-1 (the form the
//! public lists are published in). 64 bits keep false matches below one
//! in a billion even for a list of a billion passwords, at 8 bytes each.
//! A lookup is a binary search with positioned reads (no memory map, no
//! loading): about 30 reads of 8 bytes on a billion entries, served from
//! the page cache once warm.

use std::fs::File;
use std::io::{BufRead, BufWriter, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

use anyhow::Context;
use sha1::{Digest, Sha1};

const MAGIC: &[u8; 8] = b"HWBREACH";
const HEADER: u64 = 16;

/// An opened list.
#[derive(Debug)]
pub struct BreachedList {
    file: File,
    entries: u64,
}

fn key(password: &str) -> u64 {
    let d = Sha1::digest(password.as_bytes());
    u64::from_be_bytes(d[..8].try_into().expect("8 bytes"))
}

impl BreachedList {
    /// Open and check a list written by [`import`].
    pub fn open(path: &Path) -> anyhow::Result<BreachedList> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut head = [0u8; 16];
        file.read_exact_at(&mut head, 0).with_context(|| {
            format!("{}: too short for a breached-password list", path.display())
        })?;
        if &head[..8] != MAGIC {
            anyhow::bail!(
                "{}: not a breached-password list (make one with `engine user breached-import`)",
                path.display()
            );
        }
        let entries = u64::from_be_bytes(head[8..].try_into().expect("8 bytes"));
        let len = file.metadata()?.len();
        if len != HEADER + entries * 8 {
            anyhow::bail!(
                "{}: truncated breached-password list ({len} bytes for {entries} entries)",
                path.display()
            );
        }
        Ok(BreachedList { file, entries })
    }

    pub fn entries(&self) -> u64 {
        self.entries
    }

    fn at(&self, i: u64) -> std::io::Result<u64> {
        let mut b = [0u8; 8];
        self.file.read_exact_at(&mut b, HEADER + i * 8)?;
        Ok(u64::from_be_bytes(b))
    }

    /// Whether `password` is on the list. Blocking file reads: async
    /// callers run it with `spawn_blocking`.
    pub fn contains(&self, password: &str) -> std::io::Result<bool> {
        let k = key(password);
        let (mut lo, mut hi) = (0u64, self.entries);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.at(mid)?.cmp(&k) {
                std::cmp::Ordering::Equal => return Ok(true),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Ok(false)
    }
}

/// Turn a downloaded list into the file [`BreachedList`] reads. `input`
/// has one `SHA1HEX[:COUNT]` per line, sorted by hash (the downloader's
/// output is); lines seen fewer than `min_count` times are left out (0
/// keeps all). Streams: memory use does not grow with the list. Returns
/// the entries written.
pub fn import(input: impl BufRead, out: &Path, min_count: u64) -> anyhow::Result<u64> {
    let tmp = out.with_extension("partial");
    let mut w =
        BufWriter::new(File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?);
    w.write_all(MAGIC)?;
    w.write_all(&0u64.to_be_bytes())?;
    let (mut n, mut last) = (0u64, None::<u64>);
    for (i, line) in input.lines().enumerate() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (hash, count) = line.split_once(':').unwrap_or((line, ""));
        let bad = || anyhow::anyhow!("line {}: expected a SHA-1 in hex, then `:count`", i + 1);
        if hash.len() != 40 {
            return Err(bad());
        }
        let k = u64::from_str_radix(&hash[..16], 16).map_err(|_| bad())?;
        if min_count > 0 && count.parse::<u64>().unwrap_or(u64::MAX) < min_count {
            continue;
        }
        match last {
            Some(l) if k < l => {
                anyhow::bail!(
                    "line {}: the list must be sorted by hash (the downloader's is)",
                    i + 1
                )
            }
            Some(l) if k == l => continue,
            _ => {}
        }
        w.write_all(&k.to_be_bytes())?;
        last = Some(k);
        n += 1;
    }
    let file = w.into_inner().map_err(|e| e.into_error())?;
    file.write_all_at(&n.to_be_bytes(), 8)?;
    file.sync_all()?;
    std::fs::rename(&tmp, out).with_context(|| format!("writing {}", out.display()))?;
    Ok(n)
}

/// `SHA1HEX` of a password, upper case as the public lists write it (for
/// fixtures and tests).
pub fn sha1_hex(password: &str) -> String {
    Sha1::digest(password.as_bytes())
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_and_finds() {
        let dir = tempfile::tempdir().unwrap();
        let mut lines: Vec<String> = [
            "password1234",
            "qwertyuiopasdf",
            "letmein12345",
            "rare-one-here",
        ]
        .iter()
        .enumerate()
        .map(|(i, p)| {
            format!(
                "{}:{}",
                sha1_hex(p),
                if *p == "rare-one-here" { 1 } else { 100 + i }
            )
        })
        .collect();
        lines.sort();
        lines.insert(1, lines[0].clone()); // duplicates are dropped
        let out = dir.path().join("breached.bin");
        let n = import(lines.join("\n").as_bytes(), &out, 2).unwrap();
        assert_eq!(n, 3);
        let list = BreachedList::open(&out).unwrap();
        assert_eq!(list.entries(), 3);
        assert!(list.contains("password1234").unwrap());
        assert!(list.contains("letmein12345").unwrap());
        assert!(!list.contains("rare-one-here").unwrap(), "below min_count");
        assert!(!list.contains("a long enough passphrase").unwrap());

        lines.reverse();
        assert!(
            import(lines.join("\n").as_bytes(), &out, 0).is_err(),
            "unsorted"
        );
        std::fs::write(&out, b"nope").unwrap();
        assert!(BreachedList::open(&out).is_err());
    }
}
