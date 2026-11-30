//! Flash messages: one short message carried across a redirect after a
//! form action ("Saved.", "12 items published, 1 failed"), shown once on
//! the next page and then gone (the contrib set; DECISIONS.md, "Contrib set
//! and SEO").
//!
//! The message travels in a cookie that lives a minute
//! (`__Host-hammerwright_flash`, `HttpOnly`, `SameSite=Lax`), so the URL
//! stays clean and a reload does not show it again. The page that shows
//! it prints it in a polite live region (`role="status"`): a screen reader
//! announces it without moving focus, and nothing takes the keyboard away
//! from where the visitor was.
//!
//! The admin reads it through [`layer`] (the message is taken when a page
//! prints it, and the cookie is cleared in that page's response); pages
//! rendered per request read it with [`read`] and clear it with
//! [`clear_cookie`].

use std::cell::RefCell;

use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde::Serialize;

/// The cookie's name with `Secure` cookies (`__Host-` prefix) and without.
pub const COOKIE_SECURE: &str = "__Host-hammerwright_flash";
pub const COOKIE_PLAIN: &str = "hammerwright_flash";

/// Longest message kept, in characters.
pub const MAX_CHARS: usize = 300;

/// How long an unread message waits, in seconds.
const MAX_AGE: u64 = 60;

const ENCODE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'%')
    .add(b',')
    .add(b';')
    .add(b'\\')
    .add(b'<')
    .add(b'>');

/// What kind of message: how it is styled and worded for assistive
/// technology. All are polite: none interrupts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Success,
    Info,
    Warning,
    Error,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Success => "success",
            Kind::Info => "info",
            Kind::Warning => "warning",
            Kind::Error => "error",
        }
    }
    fn parse(s: &str) -> Option<Kind> {
        [Kind::Success, Kind::Info, Kind::Warning, Kind::Error]
            .into_iter()
            .find(|k| k.as_str() == s)
    }
}

/// A message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Flash {
    pub kind: Kind,
    pub text: String,
}

impl Flash {
    pub fn new(kind: Kind, text: impl Into<String>) -> Flash {
        let text: String = text.into();
        Flash {
            kind,
            text: text.chars().take(MAX_CHARS).collect(),
        }
    }
    pub fn success(text: impl Into<String>) -> Flash {
        Flash::new(Kind::Success, text)
    }
    pub fn warning(text: impl Into<String>) -> Flash {
        Flash::new(Kind::Warning, text)
    }
    pub fn error(text: impl Into<String>) -> Flash {
        Flash::new(Kind::Error, text)
    }
}

fn name(secure: bool) -> &'static str {
    if secure { COOKIE_SECURE } else { COOKIE_PLAIN }
}

/// The `Set-Cookie` value carrying `f` to the next page.
pub fn set_cookie(f: &Flash, secure: bool) -> HeaderValue {
    let value = format!(
        "{}:{}",
        f.kind.as_str(),
        utf8_percent_encode(&f.text, ENCODE)
    );
    crate::web::set_cookie(name(secure), &value, MAX_AGE, secure, "Lax")
}

/// The `Set-Cookie` value that removes the message.
pub fn clear_cookie(secure: bool) -> HeaderValue {
    crate::web::set_cookie(name(secure), "", 0, secure, "Lax")
}

/// The message in the request's cookie, if any, and whether it came in
/// the `Secure` cookie.
pub fn read(headers: &HeaderMap) -> Option<(Flash, bool)> {
    let (raw, secure) = crate::web::cookie(headers, COOKIE_SECURE)
        .map(|v| (v, true))
        .or_else(|| crate::web::cookie(headers, COOKIE_PLAIN).map(|v| (v, false)))?;
    let (kind, text) = raw.split_once(':')?;
    let kind = Kind::parse(kind)?;
    let text = percent_decode_str(text).decode_utf8().ok()?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some((Flash::new(kind, text), secure))
}

struct Slot {
    flash: Option<Flash>,
    secure: bool,
    taken: bool,
}

tokio::task_local! {
    static CURRENT: RefCell<Slot>;
}

/// The message of the request being handled (inside [`layer`]), marked
/// as shown: the response clears its cookie. `None` outside the layer or
/// when there is none.
pub fn take() -> Option<Flash> {
    CURRENT
        .try_with(|s| {
            let mut s = s.borrow_mut();
            if s.flash.is_some() {
                s.taken = true;
            }
            s.flash.clone()
        })
        .ok()
        .flatten()
}

/// Middleware for a router whose pages show flash messages (the admin):
/// the request's message is available to [`take`], and when a page took
/// it, its response clears the cookie (unless the response sets a new
/// message itself).
pub async fn layer(req: Request, next: Next) -> Response {
    let found = read(req.headers());
    let Some((flash, secure)) = found else {
        // No cookie: nothing to carry (the common case costs one header
        // scan).
        return next.run(req).await;
    };
    let slot = RefCell::new(Slot {
        flash: Some(flash),
        secure,
        taken: false,
    });
    CURRENT
        .scope(slot, async move {
            let mut resp = next.run(req).await;
            let (taken, secure) = CURRENT.with(|s| {
                let s = s.borrow();
                (s.taken, s.secure)
            });
            let sets_new = resp
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|v| v.to_str().is_ok_and(|v| v.contains("hammerwright_flash=")));
            if taken && !sets_new {
                resp.headers_mut()
                    .append(header::SET_COOKIE, clear_cookie(secure));
            }
            resp
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_round_trips_through_its_cookie() {
        let f = Flash::success("3 items published; 1 failed: \"x\" <b>");
        let set = set_cookie(&f, true);
        let s = set.to_str().unwrap();
        assert!(s.starts_with("__Host-hammerwright_flash=success:"), "{s}");
        assert!(s.contains("Max-Age=60") && s.contains("Secure") && s.contains("HttpOnly"));
        let value = s.split(';').next().unwrap();
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_str(value).unwrap());
        let (back, secure) = read(&h).unwrap();
        assert!(secure);
        assert_eq!(back, f);
        // Unknown kinds and empty texts are no message.
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("hammerwright_flash=shout:hi"),
        );
        assert!(read(&h).is_none());
        assert_eq!(
            Flash::success("x".repeat(500)).text.chars().count(),
            MAX_CHARS
        );
    }
}
