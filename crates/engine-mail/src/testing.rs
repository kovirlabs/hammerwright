//! Reading messages back from a local Mailpit SMTP sink in tests
//! (`deploy/compose.mailpit.yml`).
//!
//! Tests that need it read `ENGINE_TEST_SMTP_URL` (where to send) and
//! `ENGINE_TEST_MAILPIT_URL` (Mailpit's HTTP API) and skip without them.
//! Recipients are unique `@example.test` addresses (a reserved domain), and
//! Mailpit relays nothing, so no test mail can leave the machine.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::Value as Json;

pub const SMTP_ENV: &str = "ENGINE_TEST_SMTP_URL";
pub const MAILPIT_ENV: &str = "ENGINE_TEST_MAILPIT_URL";

/// Mailpit's API, or `None` (after saying why) when not configured.
#[derive(Debug, Clone)]
pub struct Mailpit {
    pub smtp_url: String,
    host: String,
    port: u16,
}

/// A message as read back from Mailpit.
#[derive(Debug, Clone)]
pub struct Received {
    pub id: String,
    pub subject: String,
    pub to: Vec<String>,
    pub from: String,
    pub text: String,
    pub html: String,
}

impl Mailpit {
    pub fn from_env(test: &str) -> Option<Mailpit> {
        let (Ok(smtp_url), Ok(api)) = (std::env::var(SMTP_ENV), std::env::var(MAILPIT_ENV)) else {
            eprintln!(
                "skipping {test}: set {SMTP_ENV} and {MAILPIT_ENV} (scripts/test-postgres.sh)"
            );
            return None;
        };
        let hostport = api
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .to_string();
        let (host, port) = hostport
            .rsplit_once(':')
            .map(|(h, p)| (h.to_string(), p.parse().unwrap_or(80)))
            .unwrap_or((hostport.clone(), 80));
        Some(Mailpit {
            smtp_url,
            host,
            port,
        })
    }

    /// A fresh recipient address nobody else uses.
    pub fn address(prefix: &str) -> String {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{prefix}-{}-{n}@example.test", std::process::id())
    }

    pub fn get(&self, path: &str) -> Result<Json> {
        Ok(serde_json::from_slice(&self.get_bytes(path)?)?)
    }

    /// A message as received, headers and all (`/api/v1/message/<id>/raw`).
    pub fn raw(&self, id: &str) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.raw_bytes(id)?).into_owned())
    }

    /// [`Mailpit::raw`], byte for byte.
    pub fn raw_bytes(&self, id: &str) -> Result<Vec<u8>> {
        self.get_bytes(&format!("/api/v1/message/{id}/raw"))
    }

    fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        let mut s = TcpStream::connect((self.host.as_str(), self.port))
            .with_context(|| format!("connecting to Mailpit at {}:{}", self.host, self.port))?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {}:{}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
            self.host, self.port
        )?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw)?;
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .context("bad HTTP response")?;
        let head = String::from_utf8_lossy(&raw[..split]).to_lowercase();
        let mut body = raw[split + 4..].to_vec();
        if head.contains("transfer-encoding: chunked") {
            body = dechunk(&body);
        }
        if !head.starts_with("http/1.1 200") {
            bail!("Mailpit {path}: {}", head.lines().next().unwrap_or(""));
        }
        Ok(body)
    }

    /// Messages to `address`, newest first.
    pub fn messages_to(&self, address: &str) -> Result<Vec<Received>> {
        let q: String = format!("to:\"{address}\"")
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_') {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        let list = self.get(&format!("/api/v1/search?query={q}"))?;
        let mut out = Vec::new();
        for m in list["messages"].as_array().cloned().unwrap_or_default() {
            let id = m["ID"].as_str().unwrap_or("").to_string();
            let full = self.get(&format!("/api/v1/message/{id}"))?;
            out.push(Received {
                id,
                subject: full["Subject"].as_str().unwrap_or("").to_string(),
                to: full["To"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t["Address"].as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                from: full["From"]["Address"].as_str().unwrap_or("").to_string(),
                text: full["Text"].as_str().unwrap_or("").to_string(),
                html: full["HTML"].as_str().unwrap_or("").to_string(),
            });
        }
        Ok(out)
    }

    /// Wait up to `timeout` for `n` messages to `address`.
    pub fn wait_for(&self, address: &str, n: usize, timeout: Duration) -> Result<Vec<Received>> {
        let start = Instant::now();
        loop {
            let got = self.messages_to(address)?;
            if got.len() >= n {
                return Ok(got);
            }
            if start.elapsed() > timeout {
                bail!(
                    "expected {n} message(s) to {address} within {timeout:?}, got {}",
                    got.len()
                );
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Wait up to `timeout` for a message to `address` whose subject starts
    /// with `subject`; the newest such message. Counting messages is not
    /// enough where other mail (a new-device sign-in alert, say) can reach
    /// the same address in between.
    pub fn wait_for_subject(
        &self,
        address: &str,
        subject: &str,
        timeout: Duration,
    ) -> Result<Received> {
        let start = Instant::now();
        loop {
            let got = self.messages_to(address)?;
            if let Some(m) = got.into_iter().find(|m| m.subject.starts_with(subject)) {
                return Ok(m);
            }
            if start.elapsed() > timeout {
                bail!("no message to {address} with subject {subject:?} within {timeout:?}");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(i) = rest.windows(2).position(|w| w == b"\r\n") {
        let size =
            usize::from_str_radix(String::from_utf8_lossy(&rest[..i]).trim(), 16).unwrap_or(0);
        if size == 0 || rest.len() < i + 2 + size {
            break;
        }
        out.extend_from_slice(&rest[i + 2..i + 2 + size]);
        rest = &rest[i + 2 + size..];
        if rest.starts_with(b"\r\n") {
            rest = &rest[2..];
        }
    }
    out
}

/// A fake mail provider: builds the signed webhook requests a real one
/// would send ([`crate::web`]), for tests and local trials. Nothing leaves
/// the machine.
pub struct FakeProvider {
    pub secret: String,
}

impl FakeProvider {
    pub fn new(secret: &str) -> FakeProvider {
        FakeProvider {
            secret: secret.to_string(),
        }
    }

    /// The `Hammerwright-Signature` value for `body`, signed now.
    pub fn sign(&self, body: &[u8]) -> String {
        self.sign_at(body, engine_db::Timestamp::now().unix())
    }

    pub fn sign_at(&self, body: &[u8], unix: i64) -> String {
        engine_webhooks::signature::header(&self.secret, unix, body)
    }

    /// The body of an inbound delivery of `raw` to `recipients`.
    pub fn inbound_body(envelope_from: &str, recipients: &[&str], raw: &[u8]) -> Vec<u8> {
        use base64::Engine as _;
        serde_json::to_vec(&serde_json::json!({
            "envelope_from": envelope_from,
            "recipients": recipients,
            "raw": base64::engine::general_purpose::STANDARD.encode(raw),
        }))
        .expect("json")
    }

    /// The body of a delivery report: (type, address, permanent).
    pub fn events_body(events: &[(&str, &str, bool)]) -> Vec<u8> {
        let ev: Vec<Json> = events
            .iter()
            .map(|(t, a, p)| {
                serde_json::json!({ "type": t, "address": a, "permanent": p, "detail": "fake" })
            })
            .collect();
        serde_json::to_vec(&serde_json::json!({ "events": ev })).expect("json")
    }
}

/// Check the DKIM signature of `selector` on `message`, as received,
/// against the published `record` (RSA of 2048 bits or more). For tests:
/// its canonicalisation is written apart from the signer's
/// ([`crate::dkim`]), so a mistake in one does not hide in the other.
pub fn verify_dkim(message: &[u8], selector: &str, record: &str) -> Result<()> {
    verify_dkim_with(
        message,
        selector,
        record,
        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
    )
}

pub(crate) fn verify_dkim_with(
    message: &[u8],
    selector: &str,
    record: &str,
    algorithm: &'static ring::signature::RsaParameters,
) -> Result<()> {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD;
    // One char per byte, so 8-bit text survives the string work.
    let text: String = message.iter().map(|b| *b as char).collect();
    let bytes = |s: &str| s.chars().map(|c| c as u8).collect::<Vec<u8>>();
    let tags = |v: &str| -> std::collections::HashMap<String, String> {
        v.split(';')
            .filter_map(|t| t.split_once('='))
            .map(|(k, v)| {
                let v = v.split_whitespace().collect::<String>();
                (k.trim().to_string(), v)
            })
            .collect()
    };
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut fields: Vec<String> = Vec::new();
    for line in head.trim_end_matches("\r\n").split("\r\n") {
        match fields.last_mut() {
            Some(f) if line.starts_with([' ', '\t']) => f.push_str(line),
            _ => fields.push(line.to_string()),
        }
    }
    let squeeze = |s: &str| {
        let mut s = s.replace('\t', " ");
        while s.contains("  ") {
            s = s.replace("  ", " ");
        }
        s.trim_end_matches(' ').to_string()
    };
    let relaxed = |f: &str| {
        let (k, v) = f.split_once(':').unwrap_or((f, ""));
        format!(
            "{}:{}",
            k.trim_end().to_ascii_lowercase(),
            squeeze(v).trim_start_matches(' ')
        )
    };
    let named = |f: &str, name: &str| {
        f.split_once(':')
            .is_some_and(|(k, _)| k.trim_end().eq_ignore_ascii_case(name))
    };
    let (own, sig) = fields
        .iter()
        .filter(|f| named(f, "dkim-signature"))
        .map(|f| (f, tags(f.split_once(':').expect("a field").1)))
        .find(|(_, t)| t.get("s").map(String::as_str) == Some(selector))
        .with_context(|| format!("no DKIM signature with selector {selector}"))?;
    let tag = |k: &str| sig.get(k).with_context(|| format!("no {k}= tag"));
    if tag("v")? != "1" || tag("a")? != "rsa-sha256" || tag("c")? != "relaxed/relaxed" {
        bail!("not an rsa-sha256, relaxed/relaxed signature");
    }

    let lines: Vec<String> = body.split("\r\n").map(squeeze).collect();
    let kept = lines
        .iter()
        .rposition(|l| !l.is_empty())
        .map_or(0, |i| i + 1);
    let canonical: String = lines[..kept].iter().map(|l| format!("{l}\r\n")).collect();
    let hash = ring::digest::digest(&ring::digest::SHA256, &bytes(&canonical));
    if b64.encode(hash) != *tag("bh")? {
        bail!("the body hash does not match");
    }

    let mut left: Vec<&String> = fields.iter().collect();
    let mut data = String::new();
    for name in tag("h")?.split(':') {
        if let Some(i) = left.iter().rposition(|f| named(f, name)) {
            data.push_str(&relaxed(left.remove(i)));
            data.push_str("\r\n");
        }
    }
    // The signature's own field, without the value of its `b=`.
    let own = relaxed(own);
    let at = own
        .match_indices("b=")
        .map(|(i, _)| i)
        .find(|i| own[..*i].trim_end().ends_with(';'))
        .context("no b= tag")?;
    let end = own[at..].find(';').map_or(own.len(), |i| at + i);
    data.push_str(own[..at + 2].trim_end());
    data.push_str(&own[end..]);

    let record = tags(record);
    let spki = b64.decode(record.get("p").context("no p= in the record")?)?;
    ring::signature::UnparsedPublicKey::new(algorithm, rsa_public_key(&spki)?)
        .verify(&bytes(&data), &b64.decode(tag("b")?)?)
        .map_err(|_| anyhow::anyhow!("the signature does not match"))
}

/// The `RSAPublicKey` inside a `SubjectPublicKeyInfo`.
fn rsa_public_key(spki: &[u8]) -> Result<&[u8]> {
    fn inner(der: &[u8]) -> Option<(&[u8], &[u8])> {
        let first = *der.get(1)? as usize;
        let (len, at) = if first < 0x80 {
            (first, 2)
        } else {
            let n = first & 0x7f;
            let len = der.get(2..2 + n)?.iter();
            (len.fold(0, |a, b| a << 8 | *b as usize), 2 + n)
        };
        Some((der.get(at..at + len)?, der.get(at + len..)?))
    }
    let bits = inner(spki)
        .and_then(|(seq, _)| inner(seq))
        .and_then(|(_algorithm, rest)| inner(rest));
    bits.and_then(|(b, _)| b.strip_prefix(&[0]))
        .context("the record's p= is not an RSA public key")
}
