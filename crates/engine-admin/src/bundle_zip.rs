//! The zip container of an environment bundle ([`crate::environments`]):
//! a small writer and a bounded reader, deflate or stored entries only.
//!
//! Written here rather than taken from a zip crate: a bundle needs a
//! handful of entries in memory, and the reader must refuse what a general
//! zip library accepts (encryption, zip64, paths that leave the bundle,
//! entries whose inflated size exceeds the stated one).

use std::io::{Read, Write};

/// A zip being written in memory.
#[derive(Default)]
pub(crate) struct ZipWriter {
    buf: Vec<u8>,
    central: Vec<u8>,
    count: usize,
}

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const END: u32 = 0x0605_4b50;
/// Bit 11: the name is UTF-8.
const UTF8: u16 = 1 << 11;
/// 1980-01-01, the earliest DOS date (bundles carry no file times).
const DOS_DATE: u16 = 0x21;

fn u16le(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn u32le(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

impl ZipWriter {
    /// Add `name` with `data`, deflated when that is smaller.
    pub(crate) fn add(&mut self, name: &str, data: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.count < u16::MAX as usize,
            "too many entries for one bundle"
        );
        let crc = crc32fast::hash(data);
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(data)?;
        let deflated = enc.finish()?;
        let (method, body): (u16, &[u8]) = if deflated.len() < data.len() {
            (8, &deflated)
        } else {
            (0, data)
        };
        let too_big = |n: usize| {
            u32::try_from(n).map_err(|_| anyhow::anyhow!("a bundle is limited to 4 GiB"))
        };
        let (csize, usize_) = (too_big(body.len())?, too_big(data.len())?);
        let offset = too_big(self.buf.len())?;
        let nlen = u16::try_from(name.len())?;
        let b = &mut self.buf;
        u32le(b, LOCAL);
        for x in [20, UTF8, method, 0, DOS_DATE] {
            u16le(b, x);
        }
        for x in [crc, csize, usize_] {
            u32le(b, x);
        }
        u16le(b, nlen);
        u16le(b, 0);
        b.extend_from_slice(name.as_bytes());
        b.extend_from_slice(body);
        too_big(self.buf.len())?;
        let c = &mut self.central;
        u32le(c, CENTRAL);
        for x in [20, 20, UTF8, method, 0, DOS_DATE] {
            u16le(c, x);
        }
        for x in [crc, csize, usize_] {
            u32le(c, x);
        }
        for x in [nlen, 0, 0, 0, 0] {
            u16le(c, x);
        }
        u32le(c, 0);
        u32le(c, offset);
        c.extend_from_slice(name.as_bytes());
        self.count += 1;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> anyhow::Result<Vec<u8>> {
        let at = u32::try_from(self.buf.len())?;
        let size = u32::try_from(self.central.len())?;
        self.buf.append(&mut self.central);
        let b = &mut self.buf;
        u32le(b, END);
        let n = self.count as u16;
        for x in [0, 0, n, n] {
            u16le(b, x);
        }
        u32le(b, size);
        u32le(b, at);
        u16le(b, 0);
        Ok(self.buf)
    }
}

fn rd16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn rd32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// A bundle path is relative, `/`-separated, without `.`, `..` or empty
/// parts, and plain ASCII-ish (no backslash, no colon, no control byte).
pub(crate) fn safe_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 400
        && !p.starts_with('/')
        && !p.contains(['\\', ':', '\0'])
        && !p.chars().any(char::is_control)
        && p.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

/// Every entry of `zip`, inflated, refusing more than `max_entries`
/// entries or `max_total` inflated bytes, encrypted or zip64 entries,
/// unknown methods, unsafe paths, a repeated path and a bad checksum.
pub(crate) fn read_all(
    zip: &[u8],
    max_entries: usize,
    max_total: u64,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let bad = |w: &str| format!("not a readable bundle: {w}");
    if zip.len() < 22 {
        return Err(bad("too short"));
    }
    // The end record is in the last 22 + 65535 bytes.
    let floor = zip.len().saturating_sub(22 + 65_535);
    let end = (floor..=zip.len() - 22)
        .rev()
        .find(|&i| rd32(zip, i) == Some(END))
        .ok_or_else(|| bad("no zip directory"))?;
    let n = rd16(zip, end + 10).ok_or_else(|| bad("directory"))? as usize;
    let mut at = rd32(zip, end + 16).ok_or_else(|| bad("directory"))? as usize;
    if n > max_entries {
        return Err(format!(
            "the bundle has {n} entries, more than the {max_entries} allowed"
        ));
    }
    let mut out: Vec<(String, Vec<u8>)> = Vec::with_capacity(n);
    let mut total = 0u64;
    for _ in 0..n {
        if rd32(zip, at) != Some(CENTRAL) {
            return Err(bad("directory entry"));
        }
        let field = |o: usize| rd16(zip, at + o).ok_or_else(|| bad("directory entry"));
        let flags = field(8)?;
        let method = field(10)?;
        let crc = rd32(zip, at + 16).ok_or_else(|| bad("directory entry"))?;
        let csize = rd32(zip, at + 20).ok_or_else(|| bad("directory entry"))?;
        let size = rd32(zip, at + 24).ok_or_else(|| bad("directory entry"))?;
        let (nlen, xlen, clen) = (
            field(28)? as usize,
            field(30)? as usize,
            field(32)? as usize,
        );
        let offset = rd32(zip, at + 42).ok_or_else(|| bad("directory entry"))? as usize;
        let name = zip
            .get(at + 46..at + 46 + nlen)
            .and_then(|b| std::str::from_utf8(b).ok())
            .ok_or_else(|| bad("entry name"))?
            .to_string();
        at += 46 + nlen + xlen + clen;
        if flags & 1 != 0 {
            return Err(format!("{name}: encrypted entries are refused"));
        }
        if csize == u32::MAX || size == u32::MAX {
            return Err(format!("{name}: zip64 entries are refused"));
        }
        if name.ends_with('/') {
            continue;
        }
        if !safe_path(&name) {
            return Err(format!("{name}: the path is not allowed in a bundle"));
        }
        if out.iter().any(|(p, _)| *p == name) {
            return Err(format!("{name}: the path is in the bundle twice"));
        }
        total += u64::from(size);
        if total > max_total {
            return Err(format!(
                "the bundle unpacks to more than {} MiB, the most allowed",
                max_total / (1024 * 1024)
            ));
        }
        if rd32(zip, offset) != Some(LOCAL) {
            return Err(bad("entry header"));
        }
        let lnlen = rd16(zip, offset + 26).ok_or_else(|| bad("entry header"))? as usize;
        let lxlen = rd16(zip, offset + 28).ok_or_else(|| bad("entry header"))? as usize;
        let start = offset + 30 + lnlen + lxlen;
        let body = zip
            .get(start..start + csize as usize)
            .ok_or_else(|| bad("entry data"))?;
        let data = match method {
            0 => body.to_vec(),
            8 => {
                let mut v = Vec::with_capacity(size as usize);
                flate2::read::DeflateDecoder::new(body)
                    .take(u64::from(size) + 1)
                    .read_to_end(&mut v)
                    .map_err(|_| format!("{name}: the data could not be inflated"))?;
                v
            }
            m => return Err(format!("{name}: compression method {m} is not supported")),
        };
        if data.len() != size as usize || crc32fast::hash(&data) != crc {
            return Err(format!("{name}: the data does not match its checksum"));
        }
        out.push((name, data));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_back() {
        let mut w = ZipWriter::default();
        w.add("manifest.json", b"{}").unwrap();
        let big = "word ".repeat(2000);
        w.add("build/types/a.toml", big.as_bytes()).unwrap();
        let z = w.finish().unwrap();
        let all = read_all(&z, 10, 1 << 20).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].1, big.as_bytes());
        // Deflated: smaller than its content.
        assert!(z.len() < big.len());
    }

    #[test]
    fn refuses_bombs_and_bad_paths() {
        let mut w = ZipWriter::default();
        w.add("a", &vec![0u8; 100_000]).unwrap();
        let z = w.finish().unwrap();
        assert!(read_all(&z, 10, 1000).unwrap_err().contains("MiB"));
        assert!(read_all(&z, 0, 1 << 20).unwrap_err().contains("entries"));
        for p in ["../x", "/etc/passwd", "a/./b", "a\\b", "c:x", ""] {
            assert!(!safe_path(p), "{p}");
        }
        assert!(safe_path("build/templates/home.html"));
        let mut w = ZipWriter::default();
        w.add("../evil", b"x").unwrap();
        assert!(read_all(&w.finish().unwrap(), 10, 1 << 20).is_err());
    }
}
