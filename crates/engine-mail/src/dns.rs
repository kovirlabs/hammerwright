//! Deliverability checks for `engine doctor`: the sending domain's SPF,
//! DKIM and DMARC records, each with exactly what to add when it is
//! missing or wrong.
//!
//! TXT lookups go through [`Resolver`]: [`SystemResolver`] asks the first
//! `nameserver` of `/etc/resolv.conf` (UDP with EDNS, TCP when the answer
//! is truncated); tests use a fake. A small stub client, not a resolver
//! crate: the doctor asks three questions and needs nothing else.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// Looks up TXT records.
pub trait Resolver {
    /// The TXT records at `name` (each record's strings joined); empty
    /// when there are none.
    fn txt(&self, name: &str) -> Result<Vec<String>>;
}

/// How a check came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

/// One record's check.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub what: &'static str,
    pub level: Level,
    pub message: String,
    /// The TXT record to add or replace: (host name, value).
    pub add: Option<(String, String)>,
}

/// Check `domain`'s records. `dkim` is the configured selector and, when
/// the key could be read, the record value it should publish.
pub fn check(r: &dyn Resolver, domain: &str, dkim: Option<(&str, Option<&str>)>) -> Vec<Check> {
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    vec![
        spf(r, &domain),
        dkim_check(r, &domain, dkim),
        dmarc(r, &domain),
    ]
}

fn lookup(r: &dyn Resolver, name: &str) -> std::result::Result<Vec<String>, String> {
    r.txt(name)
        .map_err(|e| format!("lookup of {name} failed: {e:#}"))
}

fn spf(r: &dyn Resolver, domain: &str) -> Check {
    let add = Some((domain.to_string(), "v=spf1 a mx ~all".to_string()));
    let recs = match lookup(r, domain) {
        Ok(v) => v,
        Err(e) => return c("SPF", Level::Warn, e, None),
    };
    let spf: Vec<&String> = recs
        .iter()
        .filter(|t| t.to_ascii_lowercase().starts_with("v=spf1"))
        .collect();
    match spf.as_slice() {
        [] => c(
            "SPF",
            Level::Fail,
            format!(
                "no SPF record on {domain}: add a TXT record (if mail goes out through a \
                 provider, put its `include:` from the provider's documentation before `~all`)"
            ),
            add,
        ),
        [one] => {
            let l = one.to_ascii_lowercase();
            if l.split_whitespace().any(|t| t == "+all" || t == "all") {
                c(
                    "SPF",
                    Level::Fail,
                    format!(
                        "the SPF record `{one}` lets any server send as {domain}: end it with `~all` or `-all`"
                    ),
                    None,
                )
            } else {
                c("SPF", Level::Ok, format!("`{one}`"), None)
            }
        }
        _ => c(
            "SPF",
            Level::Fail,
            format!(
                "{} SPF records on {domain}: receivers then ignore all of them; merge them into one",
                spf.len()
            ),
            None,
        ),
    }
}

fn dkim_check(r: &dyn Resolver, domain: &str, dkim: Option<(&str, Option<&str>)>) -> Check {
    let Some((selector, want)) = dkim else {
        return c(
            "DKIM",
            Level::Warn,
            "no DKIM selector: set [mail] dkim_selector to the selector your mail \
             provider (or your signing relay) publishes, so its key can be checked"
                .into(),
            None,
        );
    };
    let host = format!("{selector}._domainkey.{domain}");
    let add = want.map(|w| (host.clone(), w.to_string()));
    let recs = match lookup(r, &host) {
        Ok(v) => v,
        Err(e) => return c("DKIM", Level::Warn, e, None),
    };
    let Some(found) = recs.iter().find(|t| p_of(t).is_some()) else {
        let msg = match &add {
            Some(_) => format!("no DKIM key published at {host}: add this TXT record"),
            None => format!(
                "no DKIM key published at {host}: publish the `v=DKIM1; k=rsa; p=...` record \
                 your mail provider gives you for this selector"
            ),
        };
        return c("DKIM", Level::Fail, msg, add);
    };
    match want.and_then(p_of) {
        Some(p) if p_of(found).as_deref() != Some(p.as_str()) => c(
            "DKIM",
            Level::Fail,
            format!(
                "the key published at {host} differs from the site's signing key, so receivers \
                 reject its signatures: replace the record"
            ),
            add,
        ),
        Some(_) => c(
            "DKIM",
            Level::Ok,
            format!("the site's signing key is published at {host}"),
            None,
        ),
        None => c("DKIM", Level::Ok, format!("key published at {host}"), None),
    }
}

/// The `p=` of a DKIM record, spaces removed.
fn p_of(rec: &str) -> Option<String> {
    rec.split(';')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| k.trim() == "p")
        .map(|(_, v)| v.chars().filter(|c| !c.is_whitespace()).collect::<String>())
        .filter(|p| !p.is_empty())
}

fn dmarc(r: &dyn Resolver, domain: &str) -> Check {
    let host = format!("_dmarc.{domain}");
    let add = Some((
        host.clone(),
        format!("v=DMARC1; p=none; rua=mailto:dmarc-reports@{domain}"),
    ));
    let recs = match lookup(r, &host) {
        Ok(v) => v,
        Err(e) => return c("DMARC", Level::Warn, e, None),
    };
    let found: Vec<&String> = recs
        .iter()
        .filter(|t| t.to_ascii_uppercase().starts_with("V=DMARC1"))
        .collect();
    match found.as_slice() {
        [] => c(
            "DMARC",
            Level::Fail,
            format!(
                "no DMARC record at {host}: add this TXT record (start with p=none and read \
                 the reports; move to p=quarantine once only your servers send)"
            ),
            add,
        ),
        [one] => {
            let policy = one
                .split(';')
                .filter_map(|kv| kv.split_once('='))
                .find(|(k, _)| k.trim().eq_ignore_ascii_case("p"))
                .map(|(_, v)| v.trim().to_ascii_lowercase());
            match policy.as_deref() {
                Some("none") => c(
                    "DMARC",
                    Level::Ok,
                    format!("`{one}` (monitoring only; p=quarantine once the reports are clean)"),
                    None,
                ),
                Some("quarantine" | "reject") => c("DMARC", Level::Ok, format!("`{one}`"), None),
                _ => c(
                    "DMARC",
                    Level::Fail,
                    format!("the DMARC record at {host} has no valid p= policy: replace it"),
                    add,
                ),
            }
        }
        _ => c(
            "DMARC",
            Level::Fail,
            format!("{} DMARC records at {host}: keep exactly one", found.len()),
            None,
        ),
    }
}

fn c(what: &'static str, level: Level, message: String, add: Option<(String, String)>) -> Check {
    Check {
        what,
        level,
        message,
        add,
    }
}

/// The report `engine doctor` prints.
pub fn report(domain: &str, checks: &[Check]) -> String {
    let mut out = format!("\nMail deliverability ({domain})\n");
    for ch in checks {
        let mark = match ch.level {
            Level::Ok => "ok  ",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        out.push_str(&format!("  {mark} {:<6} {}\n", ch.what, ch.message));
        if let Some((host, value)) = &ch.add {
            out.push_str(&format!(
                "         add TXT  {host}\n         value    {value}\n"
            ));
        }
    }
    out
}

/// The system's DNS server (`/etc/resolv.conf`).
pub struct SystemResolver {
    server: SocketAddr,
    timeout: Duration,
}

impl SystemResolver {
    pub fn new() -> Result<SystemResolver> {
        let conf = std::fs::read_to_string("/etc/resolv.conf").context("/etc/resolv.conf")?;
        let ip = conf
            .lines()
            .filter_map(|l| l.trim().strip_prefix("nameserver"))
            .filter_map(|s| s.trim().split('%').next()?.parse::<std::net::IpAddr>().ok())
            .next()
            .context("no nameserver in /etc/resolv.conf")?;
        Ok(SystemResolver {
            server: SocketAddr::new(ip, 53),
            timeout: Duration::from_secs(4),
        })
    }
}

impl Resolver for SystemResolver {
    fn txt(&self, name: &str) -> Result<Vec<String>> {
        let id = {
            let mut b = [0u8; 2];
            getrandom::getrandom(&mut b).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
            u16::from_be_bytes(b)
        };
        let q = query(id, name)?;
        let sock = UdpSocket::bind(if self.server.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        })?;
        sock.set_read_timeout(Some(self.timeout))?;
        sock.connect(self.server)?;
        sock.send(&q)?;
        let mut buf = vec![0u8; 4096];
        let n = loop {
            let n = sock
                .recv(&mut buf)
                .context("no answer from the DNS server")?;
            if n >= 2 && buf[..2] == id.to_be_bytes() {
                break n;
            }
        };
        if n >= 3 && buf[2] & 0x02 != 0 {
            // Truncated: ask again over TCP.
            let mut s = TcpStream::connect_timeout(&self.server, self.timeout)?;
            s.set_read_timeout(Some(self.timeout))?;
            let mut msg = (q.len() as u16).to_be_bytes().to_vec();
            msg.extend_from_slice(&q);
            s.write_all(&msg)?;
            let mut len = [0u8; 2];
            s.read_exact(&mut len)?;
            let mut resp = vec![0u8; u16::from_be_bytes(len) as usize];
            s.read_exact(&mut resp)?;
            return parse_txt(&resp, id);
        }
        parse_txt(&buf[..n], id)
    }
}

/// A TXT query for `name`, with an EDNS0 record allowing 4096-byte answers.
fn query(id: u16, name: &str) -> Result<Vec<u8>> {
    let mut q = Vec::with_capacity(64 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 1]); // RD; 1 question, 1 additional
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            bail!("{name:?} is not a domain name");
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 16, 0, 1]); // root; TXT; IN
    q.extend_from_slice(&[0, 0, 41, 0x10, 0x00, 0, 0, 0, 0, 0, 0]); // OPT, 4096
    Ok(q)
}

/// Skip a (possibly compressed) name at `i`; the index after it.
fn skip_name(b: &[u8], mut i: usize) -> Option<usize> {
    loop {
        let len = *b.get(i)? as usize;
        if len == 0 {
            return Some(i + 1);
        }
        if len & 0xC0 == 0xC0 {
            return Some(i + 2);
        }
        i += 1 + len;
    }
}

/// The TXT records of a response to query `id`.
fn parse_txt(b: &[u8], id: u16) -> Result<Vec<String>> {
    let bad = || anyhow::anyhow!("malformed DNS answer");
    if b.len() < 12 || b[..2] != id.to_be_bytes() {
        bail!("malformed DNS answer");
    }
    match b[3] & 0x0F {
        0 => {}
        3 => return Ok(Vec::new()), // NXDOMAIN: no records
        rc => bail!("the DNS server answered with error {rc}"),
    }
    let qd = u16::from_be_bytes([b[4], b[5]]) as usize;
    let an = u16::from_be_bytes([b[6], b[7]]) as usize;
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(b, i).ok_or_else(bad)? + 4;
    }
    let mut out = Vec::new();
    for _ in 0..an {
        i = skip_name(b, i).ok_or_else(bad)?;
        let h = b.get(i..i + 10).ok_or_else(bad)?;
        let rtype = u16::from_be_bytes([h[0], h[1]]);
        let len = u16::from_be_bytes([h[8], h[9]]) as usize;
        i += 10;
        let data = b.get(i..i + len).ok_or_else(bad)?;
        i += len;
        if rtype != 16 {
            continue; // a CNAME on the way
        }
        let mut s = Vec::new();
        let mut j = 0;
        while j < data.len() {
            let l = data[j] as usize;
            s.extend_from_slice(data.get(j + 1..j + 1 + l).ok_or_else(bad)?);
            j += 1 + l;
        }
        out.push(String::from_utf8_lossy(&s).into_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Fake(HashMap<&'static str, Vec<&'static str>>);
    impl Resolver for Fake {
        fn txt(&self, name: &str) -> Result<Vec<String>> {
            Ok(self
                .0
                .get(name)
                .map(|v| v.iter().map(|s| s.to_string()).collect())
                .unwrap_or_default())
        }
    }

    #[test]
    fn missing_records_say_what_to_add() {
        let r = Fake(HashMap::new());
        let cs = check(
            &r,
            "Example.test.",
            Some(("hw1", Some("v=DKIM1; k=rsa; p=ABC"))),
        );
        assert!(cs.iter().all(|c| c.level == Level::Fail), "{cs:?}");
        assert_eq!(
            cs[0].add,
            Some(("example.test".into(), "v=spf1 a mx ~all".into()))
        );
        assert_eq!(
            cs[1].add,
            Some((
                "hw1._domainkey.example.test".into(),
                "v=DKIM1; k=rsa; p=ABC".into()
            ))
        );
        assert_eq!(cs[2].add.as_ref().unwrap().0, "_dmarc.example.test");
        let text = report("example.test", &cs);
        assert!(
            text.contains("add TXT  hw1._domainkey.example.test"),
            "{text}"
        );
    }

    #[test]
    fn good_wrong_and_doubled_records() {
        let r = Fake(HashMap::from([
            (
                "example.test",
                vec!["v=spf1 include:_spf.mail.test ~all", "other"],
            ),
            (
                "hw1._domainkey.example.test",
                vec!["v=DKIM1; k=rsa; p=A B C"],
            ),
            ("_dmarc.example.test", vec!["v=DMARC1; p=reject"]),
            ("two.test", vec!["v=spf1 -all", "v=spf1 +all"]),
            ("_dmarc.two.test", vec!["v=DMARC1; rua=mailto:x@two.test"]),
        ]));
        let cs = check(
            &r,
            "example.test",
            Some(("hw1", Some("v=DKIM1; k=rsa; p=ABC"))),
        );
        assert!(cs.iter().all(|c| c.level == Level::Ok), "{cs:?}");
        let cs = check(&r, "example.test", Some(("hw1", Some("v=DKIM1; p=XYZ"))));
        assert_eq!(cs[1].level, Level::Fail);
        assert!(
            cs[1]
                .message
                .contains("differs from the site's signing key")
        );
        let cs = check(&r, "two.test", None);
        assert_eq!(cs[0].level, Level::Fail);
        assert!(cs[0].message.contains("merge"));
        assert_eq!(cs[1].level, Level::Warn);
        assert_eq!(cs[2].level, Level::Fail);
    }

    #[test]
    fn answers_parse_with_compression_and_nxdomain() {
        let q = query(7, "example.test").unwrap();
        let mut a = q[..q.len() - 11].to_vec(); // without the OPT record
        a[2] = 0x81;
        a[3] = 0x80;
        a[7] = 1; // one answer
        a[11] = 0; // no additional
        a.extend_from_slice(&[0xC0, 12, 0, 16, 0, 1, 0, 0, 0, 60, 0, 9]);
        a.extend_from_slice(&[3, b'a', b'b', b'c', 4, b'd', b'e', b'f', b'g']);
        assert_eq!(parse_txt(&a, 7).unwrap(), vec!["abcdefg".to_string()]);
        assert!(parse_txt(&a, 8).is_err());
        a.truncate(a.len() - 3);
        assert!(parse_txt(&a, 7).is_err());
        let mut nx = q.clone();
        nx[3] = 0x83;
        assert!(parse_txt(&nx, 7).unwrap().is_empty());
        assert!(query(1, "a..b").is_err());
    }
}
