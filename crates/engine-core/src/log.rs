//! Structured logs and the error-reporting hook.
//!
//! One event shape for every log line the server writes: a time, a level,
//! the message, and when known the request id, the site and the compartment
//! the work ran in. `ENGINE_LOG_FORMAT=json` writes each event as one JSON
//! object per line (for a log shipper); otherwise the same event is written
//! as a readable line. Both go to standard error.
//!
//! Errors are also handed to every [`ErrorReporter`] installed with
//! [`add_reporter`] (an extension's own sink: a file, a queue, a counter).
//! The engine calls no outside service; a reporter that wants one sends
//! from its own task, since [`ErrorReporter::report`] runs on the thread
//! that logged.
//!
//! Nothing here runs per request unless something is logged: the request
//! id is read from the request's `x-request-id` header (or made up) only
//! when a line is written, and the compartment comes from the task's
//! [`crate::compartments::Scope`], which is set anyway.
//!
//! Secrets stay out by construction: callers log messages and error chains,
//! never configuration or credential values (see `engine credentials`).

use std::io::Write as _;
use std::sync::{Arc, OnceLock, RwLock};

use serde::Serialize;

/// Environment variable choosing the format: `json`, or anything else for
/// text.
pub const FORMAT_ENV: &str = "ENGINE_LOG_FORMAT";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// One log event.
#[derive(Debug, Clone, Serialize)]
pub struct Event<'a> {
    /// RFC 3339, UTC.
    pub ts: String,
    pub level: Level,
    pub msg: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compartment: Option<&'static str>,
}

impl Event<'_> {
    /// The event as one JSON line (no trailing newline).
    pub fn json(&self) -> String {
        serde_json::to_string(self).expect("an event serialises")
    }

    /// The event as one readable line (no trailing newline).
    pub fn text(&self) -> String {
        let mut s = format!("{} {}", self.ts, self.level.as_str());
        for (k, v) in [
            ("site", self.site),
            ("compartment", self.compartment),
            ("request", self.request_id),
        ] {
            if let Some(v) = v {
                s.push_str(&format!(" {k}={v}"));
            }
        }
        s.push_str(": ");
        s.push_str(self.msg);
        s
    }
}

/// Receives every error event (after it is written to the log).
pub trait ErrorReporter: Send + Sync {
    fn report(&self, event: &Event<'_>);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
}

impl Format {
    /// From `ENGINE_LOG_FORMAT`.
    pub fn from_env() -> Format {
        match std::env::var(FORMAT_ENV).as_deref().map(str::trim) {
            Ok(v) if v.eq_ignore_ascii_case("json") => Format::Json,
            _ => Format::Text,
        }
    }
}

struct Logger {
    format: Format,
    site: Option<String>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();
static REPORTERS: RwLock<Vec<Arc<dyn ErrorReporter>>> = RwLock::new(Vec::new());

/// Set the format and the site name stamped on every line (once per
/// process; later calls are ignored). Before it, lines are text, without a
/// site.
pub fn init(format: Format, site: Option<String>) {
    let _ = LOGGER.set(Logger { format, site });
}

/// Hand every later error event to `r` too.
pub fn add_reporter(r: Arc<dyn ErrorReporter>) {
    REPORTERS.write().expect("reporters lock").push(r);
}

/// The request id for a log line: the `x-request-id` header when it is a
/// sane token (1 to 64 of `A-Za-z0-9._-`), else a new random one.
pub fn request_id(header: Option<&str>) -> String {
    match header {
        Some(h)
            if (1..=64).contains(&h.len())
                && h.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')) =>
        {
            h.to_string()
        }
        _ => {
            let mut b = [0u8; 8];
            // A log line is not worth failing over: zeros if the source is
            // unavailable.
            let _ = getrandom_fill(&mut b);
            b.iter().map(|x| format!("{x:02x}")).collect()
        }
    }
}

fn getrandom_fill(b: &mut [u8]) -> std::io::Result<()> {
    std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, b))
}

/// `text` with the password of every URL in it hidden
/// (`postgres://app:s3cret@db/x` → `postgres://app:***@db/x`): error chains
/// from drivers can quote a connection URL. Used for every log line and
/// for the health report's reasons.
pub fn scrub(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("://") {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        // The authority: up to the path, the query or a space.
        let end = tail
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .unwrap_or(tail.len());
        let auth = &tail[..end];
        match auth
            .rfind('@')
            .and_then(|at| auth[..at].find(':').map(|c| (c, at)))
        {
            Some((colon, at)) => {
                out.push_str(&auth[..=colon]);
                out.push_str("***");
                out.push_str(&auth[at..]);
            }
            None => out.push_str(auth),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

/// Write one event at `level`; `request` is the request's `x-request-id`
/// header (`Some("")` for a request without one: an id is made up), `None`
/// for work outside a request.
pub fn emit(level: Level, request: Option<&str>, msg: &str) {
    let rid = request.map(|h| request_id(Some(h).filter(|h| !h.is_empty())));
    let msg = &*scrub(msg);
    let logger = LOGGER.get();
    let event = Event {
        ts: jiff::Timestamp::now().to_string(),
        level,
        msg,
        request_id: rid.as_deref(),
        site: logger.and_then(|l| l.site.as_deref()),
        compartment: crate::compartments::current().map(|s| s.compartment.name()),
    };
    let line = match logger.map_or(Format::Text, |l| l.format) {
        Format::Json => event.json(),
        Format::Text => event.text(),
    };
    let _ = writeln!(std::io::stderr().lock(), "{line}");
    if level == Level::Error {
        let reporters = REPORTERS.read().expect("reporters lock").clone();
        for r in reporters {
            r.report(&event);
        }
    }
}

pub fn info(msg: &str) {
    emit(Level::Info, None, msg);
}

pub fn warn(msg: &str) {
    emit(Level::Warn, None, msg);
}

pub fn error(msg: &str) {
    emit(Level::Error, None, msg);
}

/// An error while serving a request (`x_request_id`: its header, if any).
pub fn request_error(x_request_id: Option<&str>, msg: &str) {
    emit(Level::Error, Some(x_request_id.unwrap_or("")), msg);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn json_line_has_the_fields_and_skips_unknown_ones() {
        let e = Event {
            ts: "2026-12-02T00:00:00Z".into(),
            level: Level::Error,
            msg: "render \"x\" failed",
            request_id: Some("abc"),
            site: Some("demo"),
            compartment: Some("pages"),
        };
        let v: serde_json::Value = serde_json::from_str(&e.json()).unwrap();
        assert_eq!(v["level"], "error");
        assert_eq!(v["msg"], "render \"x\" failed");
        assert_eq!(v["request_id"], "abc");
        assert_eq!(v["site"], "demo");
        assert_eq!(v["compartment"], "pages");
        let bare = Event {
            request_id: None,
            site: None,
            compartment: None,
            ..e
        };
        assert!(!bare.json().contains("request_id"));
        assert_eq!(
            bare.text(),
            "2026-12-02T00:00:00Z error: render \"x\" failed"
        );
    }

    #[test]
    fn url_passwords_are_scrubbed() {
        assert_eq!(
            scrub("connect postgres://app:s3cret@db:5432/x?sslmode=require failed"),
            "connect postgres://app:***@db:5432/x?sslmode=require failed"
        );
        assert_eq!(
            scrub("smtp://u:p@h and https://ok.example/a:b@c"),
            "smtp://u:***@h and https://ok.example/a:b@c"
        );
        assert_eq!(scrub("no urls here"), "no urls here");
        assert_eq!(scrub("http://host:8080/x"), "http://host:8080/x");
    }

    #[test]
    fn request_ids_are_kept_when_sane_and_made_up_otherwise() {
        assert_eq!(request_id(Some("req-1.a_b")), "req-1.a_b");
        let made = request_id(Some("bad id\n{\"level\":\"info\"}"));
        assert_eq!(made.len(), 16);
        assert!(made.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(request_id(None).len(), 16);
    }

    #[test]
    fn errors_reach_the_reporters_and_other_levels_do_not() {
        struct Sink(Mutex<Vec<String>>);
        impl ErrorReporter for Sink {
            fn report(&self, e: &Event<'_>) {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{}|{}", e.msg, e.request_id.is_some()));
            }
        }
        let sink = Arc::new(Sink(Mutex::new(Vec::new())));
        add_reporter(sink.clone());
        info("log-test: an info line");
        request_error(Some("r-7"), "log-test: an error");
        let got: Vec<String> = sink
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.starts_with("log-test"))
            .cloned()
            .collect();
        assert_eq!(got, ["log-test: an error|true"]);
    }
}
