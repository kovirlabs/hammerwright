//! The user-content origin: visitors' uploads are handed out from a host
//! name of their own (`[media] user_content_url`), never from the site's
//! or the admin's origin. A file there shares no cookies, storage or
//! script origin with the site, so even a file a browser misreads cannot
//! act as the site or its administrators.
//!
//! That host serves only [`PREFIX`] links, signed by the admin for one
//! file and a few minutes ([`sign`]); every other path there is an empty
//! `404`, and [`PREFIX`] is an empty `404` on every other host. Without a
//! user-content origin the same files are downloaded from the admin under
//! the strict headers alone (a `sandbox` CSP, `attachment`, `nosniff`).

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tower::ServiceExt;

/// The paths served on the user-content origin.
pub const PREFIX: &str = "/_engine/uc/";

/// How long a signed link works.
pub const LINK_SECONDS: i64 = 300;

fn mac(key: &[u8; 32], id: i64, expires: i64) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    m.update(format!("uc:{id}:{expires}").as_bytes());
    let out = m.finalize().into_bytes();
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// The query of a link to file `id` that works until `now + LINK_SECONDS`.
pub fn sign(key: &[u8; 32], id: i64, now: i64) -> String {
    let e = now + LINK_SECONDS;
    format!("e={e}&s={}", mac(key, id, e))
}

/// Whether `query` (`e=..&s=..`) is a live signature for file `id`.
pub fn verify(key: &[u8; 32], id: i64, query: &str, now: i64) -> bool {
    let (mut e, mut s) = (None, None);
    for kv in query.split('&') {
        match kv.split_once('=') {
            Some(("e", v)) => e = v.parse::<i64>().ok(),
            Some(("s", v)) => s = Some(v),
            _ => {}
        }
    }
    let (Some(e), Some(s)) = (e, s) else {
        return false;
    };
    if e < now || e > now + LINK_SECONDS {
        return false;
    }
    let want = mac(key, id, e);
    want.len() == s.len()
        && want
            .bytes()
            .zip(s.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// The user-content host and what it serves.
pub struct UserContent {
    host: String,
    router: axum::Router,
}

impl UserContent {
    /// `url`: `[media] user_content_url`; `router` answers [`PREFIX`].
    pub fn new(url: &str, router: axum::Router) -> Option<Self> {
        Some(UserContent {
            host: crate::door::authority(url)?,
            router,
        })
    }
}

fn empty_404() -> Response {
    let mut r = StatusCode::NOT_FOUND.into_response();
    r.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The outermost layer (outside the admin door): the user-content host
/// reaches only its own routes; nothing else reaches them.
pub async fn layer(
    State(uc): State<Arc<UserContent>>,
    req: Request,
    next: axum::middleware::Next,
) -> Response {
    let host = crate::door::request_host(&req)
        .map(|h| h.trim_end_matches('.'))
        .unwrap_or("");
    let ours = req.uri().path().starts_with(PREFIX);
    if host.eq_ignore_ascii_case(&uc.host) {
        if !ours {
            return empty_404();
        }
        return match uc.router.clone().oneshot(req).await {
            Ok(r) => r,
            Err(e) => match e {},
        };
    }
    if ours {
        return empty_404();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_bound_to_the_file_and_expire() {
        let k = [7u8; 32];
        let q = sign(&k, 42, 1_000);
        assert!(verify(&k, 42, &q, 1_000));
        assert!(verify(&k, 42, &q, 1_000 + LINK_SECONDS));
        assert!(!verify(&k, 42, &q, 1_001 + LINK_SECONDS), "expired");
        assert!(!verify(&k, 43, &q, 1_000), "another file");
        assert!(!verify(&[8u8; 32], 42, &q, 1_000), "another key");
        // A far-future expiry is refused even with a valid MAC.
        let far = 1_000 + LINK_SECONDS * 10;
        let forged = format!("e={far}&s={}", mac(&k, 42, far));
        assert!(!verify(&k, 42, &forged, 1_000));
        assert!(!verify(&k, 42, "e=1300", 1_000));
        assert!(!verify(&k, 42, "", 1_000));
    }
}
