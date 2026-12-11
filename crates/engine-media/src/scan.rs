//! The optional malware scan of uploads.
//!
//! Off by default. With `[media] clamav = "tcp://127.0.0.1:3310"` (or
//! `"unix:/run/clamav/clamd.ctl"`), every upload's original bytes are sent
//! to a ClamAV daemon (`clamd`, its `INSTREAM` command) before anything is
//! decoded or stored:
//!
//! * a match refuses the upload; nothing is written;
//! * a clean answer clears a visitor's upload at once;
//! * no answer (daemon down, timeout, size limit) keeps a visitor's upload
//!   in quarantine for a moderator, and refuses an editor's upload with
//!   "try again" (fail closed: nothing unscanned is ever published).
//!
//! The scanner is a trait so tests (and other scanners later) plug in.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// What a scanner said about a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Clean,
    /// The signature that matched.
    Infected(String),
}

/// A malware scanner.
pub trait Scanner: Send + Sync + std::fmt::Debug {
    /// Scan `bytes`. `Err` means the scanner could not decide.
    fn scan<'a>(
        &'a self,
        bytes: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Verdict, String>> + Send + 'a>>;
}

/// Where `clamd` listens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClamdAddr {
    Tcp(String),
    Unix(std::path::PathBuf),
}

impl ClamdAddr {
    /// `tcp://host:port` or `unix:/path`.
    pub fn parse(s: &str) -> Result<Self, String> {
        if let Some(a) = s.strip_prefix("tcp://") {
            if a.is_empty() || !a.contains(':') {
                return Err(format!("[media] clamav `{s}`: tcp:// needs host:port"));
            }
            return Ok(ClamdAddr::Tcp(a.trim_end_matches('/').to_string()));
        }
        if let Some(p) = s.strip_prefix("unix:") {
            let p = std::path::PathBuf::from(p);
            if !p.is_absolute() {
                return Err(format!(
                    "[media] clamav `{s}`: unix: needs an absolute path"
                ));
            }
            return Ok(ClamdAddr::Unix(p));
        }
        Err(format!(
            "[media] clamav `{s}` must be tcp://host:port or unix:/path"
        ))
    }
}

/// A `clamd` client (`INSTREAM`).
#[derive(Debug, Clone)]
pub struct Clamd {
    addr: ClamdAddr,
    timeout: Duration,
}

/// The longest a scan may take before the upload is held instead.
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(20);
/// `INSTREAM` chunk size (clamd's `StreamMaxLength` bounds the total).
const CHUNK: usize = 64 * 1024;

impl Clamd {
    pub fn new(addr: ClamdAddr) -> Self {
        Clamd {
            addr,
            timeout: SCAN_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    async fn run(&self, bytes: &[u8]) -> Result<Verdict, String> {
        match &self.addr {
            ClamdAddr::Tcp(a) => {
                let s = tokio::net::TcpStream::connect(a)
                    .await
                    .map_err(|e| format!("clamd at {a}: {e}"))?;
                instream(s, bytes).await
            }
            #[cfg(unix)]
            ClamdAddr::Unix(p) => {
                let s = tokio::net::UnixStream::connect(p)
                    .await
                    .map_err(|e| format!("clamd at {}: {e}", p.display()))?;
                instream(s, bytes).await
            }
            #[cfg(not(unix))]
            ClamdAddr::Unix(_) => Err("unix sockets are not available here".into()),
        }
    }
}

impl Scanner for Clamd {
    fn scan<'a>(
        &'a self,
        bytes: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Verdict, String>> + Send + 'a>> {
        Box::pin(async move {
            tokio::time::timeout(self.timeout, self.run(bytes))
                .await
                .unwrap_or_else(|_| Err("clamd did not answer in time".into()))
        })
    }
}

/// Send `bytes` with `zINSTREAM` and read the answer.
async fn instream<S: AsyncRead + AsyncWrite + Unpin>(
    mut s: S,
    bytes: &[u8],
) -> Result<Verdict, String> {
    let io = |e: std::io::Error| format!("clamd: {e}");
    s.write_all(b"zINSTREAM\0").await.map_err(io)?;
    for c in bytes.chunks(CHUNK) {
        s.write_all(&(c.len() as u32).to_be_bytes())
            .await
            .map_err(io)?;
        s.write_all(c).await.map_err(io)?;
    }
    s.write_all(&0u32.to_be_bytes()).await.map_err(io)?;
    s.flush().await.map_err(io)?;
    let mut reply = Vec::with_capacity(64);
    // The answer is one short line ending in NUL; cap it.
    let mut buf = [0u8; 256];
    loop {
        let n = s.read(&mut buf).await.map_err(io)?;
        if n == 0 {
            break;
        }
        reply.extend_from_slice(&buf[..n]);
        if reply.contains(&0) || reply.len() > 4096 {
            break;
        }
    }
    parse_reply(&reply)
}

/// `stream: OK`, `stream: <signature> FOUND`, or an error line.
pub fn parse_reply(reply: &[u8]) -> Result<Verdict, String> {
    let text = String::from_utf8_lossy(reply);
    let line = text.split('\0').next().unwrap_or("").trim();
    let body = line.strip_prefix("stream:").map(str::trim);
    match body {
        Some("OK") => Ok(Verdict::Clean),
        Some(b) if b.ends_with(" FOUND") => {
            let sig: String = b[..b.len() - " FOUND".len()]
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect();
            Ok(Verdict::Infected(sig))
        }
        _ => Err(format!(
            "clamd answered `{}`",
            line.chars().take(200).collect::<String>()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_read() {
        assert_eq!(parse_reply(b"stream: OK\0"), Ok(Verdict::Clean));
        assert_eq!(
            parse_reply(b"stream: Win.Test.EICAR_HDB-1 FOUND\0"),
            Ok(Verdict::Infected("Win.Test.EICAR_HDB-1".into()))
        );
        assert!(parse_reply(b"INSTREAM size limit exceeded. ERROR\0").is_err());
        assert!(parse_reply(b"").is_err());
    }

    #[test]
    fn addresses_parse() {
        assert_eq!(
            ClamdAddr::parse("tcp://127.0.0.1:3310"),
            Ok(ClamdAddr::Tcp("127.0.0.1:3310".into()))
        );
        assert!(ClamdAddr::parse("unix:/run/clamav/clamd.ctl").is_ok());
        assert!(ClamdAddr::parse("unix:relative").is_err());
        assert!(ClamdAddr::parse("tcp://nohost").is_err());
        assert!(ClamdAddr::parse("clamd.local").is_err());
    }

    /// A fake clamd: reads one INSTREAM, answers FOUND if the stream holds
    /// `EICAR`, else OK. Checks the framing the real daemon expects.
    #[tokio::test]
    async fn speaks_instream_to_a_fake_daemon() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut s, _) = l.accept().await.unwrap();
                let mut cmd = [0u8; 10];
                s.read_exact(&mut cmd).await.unwrap();
                assert_eq!(&cmd, b"zINSTREAM\0");
                let mut data = Vec::new();
                loop {
                    let mut len = [0u8; 4];
                    s.read_exact(&mut len).await.unwrap();
                    let n = u32::from_be_bytes(len) as usize;
                    if n == 0 {
                        break;
                    }
                    assert!(n <= CHUNK);
                    let mut c = vec![0u8; n];
                    s.read_exact(&mut c).await.unwrap();
                    data.extend(c);
                }
                let hit = data.windows(5).any(|w| w == b"EICAR");
                let reply: &[u8] = if hit {
                    b"stream: Eicar-Test-Signature FOUND\0"
                } else {
                    b"stream: OK\0"
                };
                s.write_all(reply).await.unwrap();
            }
        });
        let c = Clamd::new(ClamdAddr::Tcp(addr));
        let mut big = vec![b'a'; CHUNK * 2 + 7];
        assert_eq!(c.scan(&big).await, Ok(Verdict::Clean));
        big.extend_from_slice(b"EICAR");
        assert_eq!(
            c.scan(&big).await,
            Ok(Verdict::Infected("Eicar-Test-Signature".into()))
        );
        server.await.unwrap();
        // Nobody listening: an error, not a verdict.
        let gone =
            Clamd::new(ClamdAddr::Tcp("127.0.0.1:1".into())).with_timeout(Duration::from_secs(2));
        assert!(gone.scan(b"x").await.is_err());
    }
}
