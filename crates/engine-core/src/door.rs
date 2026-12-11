//! The separate admin origin and its black-hole door (security notes 6.11
//! item 1; DECISIONS.md, "Separate admin origin and the black-hole door").
//!
//! With `[auth] admin_url` set, the engine knows its two names: the public
//! origin (`public_url`) and the admin origin. Every request is sorted by
//! its host before anything else runs:
//!
//! * **public origin:** everything but the admin, whose paths get the
//!   site's ordinary 404 (the public origin refuses admin routes);
//! * **admin origin with proof:** everything (the admin, sign-in, and the
//!   site itself for the visual editor's same-origin preview);
//! * **admin origin without proof, and every other name:** the black hole,
//!   one fixed answer ([`hole`]) with the same status, bytes and headers.
//!
//! The proof is a door token: a `__Host-` cookie (HttpOnly, Secure,
//! SameSite=Strict) naming an enrolment record, with a MAC under a key held
//! in memory (derived from the site key), checked against the in-memory
//! set of live enrolments. No database work, so a refusal costs nothing
//! and takes the same path whatever the host: the MAC is computed for every
//! request that is not on the public origin, over a dummy when no cookie
//! was sent. A one-time enrolment link (`/_engine/door/<token>`) is the
//! only other way through: its token carries its own MAC and expiry; the
//! handler behind the door makes it single-use in the database.
//!
//! A cookie or link that is presented but wrong feeds the closed world's
//! reflex list ([`crate::defense`], probe class `door`), on any non-public
//! name alike so the ban itself tells nothing. A passkey is still needed
//! behind the door: the door hides the admin, it never signs anyone in.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock, RwLock};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Where a one-time enrolment link leads (the token follows).
pub const ENROL_PATH: &str = "/_engine/door/";

/// How long an enrolment link stays valid.
pub const LINK_SECONDS: u64 = 15 * 60;

/// An enrolment record's identity: 16 random bytes.
pub type DeviceId = [u8; 16];

/// What the door makes of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// On the public origin.
    Public,
    /// On the admin origin, with a live door token.
    Admin,
    /// On the admin origin, with a valid, unexpired enrolment link.
    Enrol,
    /// Anything else. `strike`: a proof was presented and was wrong.
    Hole { strike: bool },
}

pub struct Door {
    public_host: String,
    admin_host: String,
    key: [u8; 32],
    cookie: &'static str,
    /// `[auth] door`: the admin origin asks for proof.
    proof: bool,
    devices: RwLock<Arc<HashSet<DeviceId>>>,
    defense: OnceLock<Arc<crate::defense::Defense>>,
}

impl std::fmt::Debug for Door {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Door")
            .field("public_host", &self.public_host)
            .field("admin_host", &self.admin_host)
            .finish_non_exhaustive()
    }
}

/// The door cookie's name (`__Host-` with `Secure` cookies).
pub fn cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-hammerwright_door"
    } else {
        "hammerwright_door"
    }
}

/// The authority (`host[:port]`, lower case) of an `http(s)://` URL.
pub fn authority(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let a = rest.split(['/', '?', '#']).next()?;
    (!a.is_empty() && !a.contains('@')).then(|| a.trim_end_matches('.').to_ascii_lowercase())
}

impl Door {
    /// `public_url`, `admin_url`: the two origins. `key`: the door key
    /// (from the site key). `secure`: `Secure` cookies. `proof`: the door
    /// is closed to clients without a door token (off: the admin origin is
    /// separate, but open).
    pub fn new(
        public_url: &str,
        admin_url: &str,
        key: [u8; 32],
        secure: bool,
        proof: bool,
    ) -> Option<Arc<Door>> {
        Some(Arc::new(Door {
            public_host: authority(public_url)?,
            admin_host: authority(admin_url)?,
            key,
            cookie: cookie_name(secure),
            proof,
            devices: RwLock::new(Arc::new(HashSet::new())),
            defense: OnceLock::new(),
        }))
    }

    /// Where failed proofs go (set once, when the closed world is on).
    pub fn set_defense(&self, d: Arc<crate::defense::Defense>) {
        let _ = self.defense.set(d);
    }

    pub fn cookie(&self) -> &'static str {
        self.cookie
    }

    pub fn admin_host(&self) -> &str {
        &self.admin_host
    }

    /// Replaces the live enrolments (loaded from the database at start and
    /// on every change).
    pub fn set_devices(&self, ids: impl IntoIterator<Item = DeviceId>) {
        *self.devices.write().unwrap_or_else(|p| p.into_inner()) =
            Arc::new(ids.into_iter().collect());
    }

    pub fn devices(&self) -> usize {
        self.devices.read().unwrap_or_else(|p| p.into_inner()).len()
    }

    fn mac(&self, kind: u8, id: &DeviceId, expires: u64) -> [u8; 16] {
        let mut m = <Hmac<Sha256> as Mac>::new_from_slice(&self.key).expect("any key length");
        m.update(&[kind]);
        m.update(id);
        m.update(&expires.to_be_bytes());
        let full = m.finalize().into_bytes();
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }

    /// The door cookie's value for an enrolment record.
    pub fn device_token(&self, id: &DeviceId) -> String {
        format!("{}.{}", hex(id), hex(&self.mac(b'd', id, 0)))
    }

    /// An enrolment link's token for link record `id`, valid until
    /// `expires` (seconds since 1970).
    pub fn link_token(&self, id: &DeviceId, expires: u64) -> String {
        format!(
            "{}.{expires:x}.{}",
            hex(id),
            hex(&self.mac(b'l', id, expires))
        )
    }

    /// The link record named by a link token whose MAC and expiry hold.
    pub fn link_id(&self, token: &str) -> Option<DeviceId> {
        let mut parts = token.splitn(3, '.');
        let id = unhex16(parts.next()?)?;
        let exp = u64::from_str_radix(parts.next()?, 16).ok()?;
        let mac = unhex16(parts.next()?)?;
        let now = crate::control::now_unix();
        let fresh = exp >= now && exp <= now + LINK_SECONDS + 60;
        (ct_eq(&mac, &self.mac(b'l', &id, exp)) & fresh).then_some(id)
    }

    /// The enrolment record a door cookie names, if its MAC holds and the
    /// record is live.
    fn device(&self, value: Option<&str>) -> Option<DeviceId> {
        // The same work with or without a cookie: a dummy is checked when
        // none (or a malformed one) was sent.
        let (id, mac, real) = match value.and_then(|v| v.split_once('.')) {
            Some((i, m)) => match (unhex16(i), unhex16(m)) {
                (Some(i), Some(m)) => (i, m, true),
                _ => ([0; 16], [0xff; 16], false),
            },
            None => ([0; 16], [0xff; 16], false),
        };
        let ok = ct_eq(&mac, &self.mac(b'd', &id, 0));
        let live = self
            .devices
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&id);
        (ok & live & real).then_some(id)
    }

    /// Sorts a request (see the module documentation).
    pub fn verdict(&self, headers: &HeaderMap, host: Option<&str>, path: &str) -> Verdict {
        let host = host.map(|h| h.trim_end_matches('.')).unwrap_or("");
        if host.eq_ignore_ascii_case(&self.public_host) {
            return Verdict::Public;
        }
        let admin = host.eq_ignore_ascii_case(&self.admin_host);
        let sent = crate::control::cookie(headers, self.cookie);
        let device = self.device(sent.as_deref());
        let link = path
            .strip_prefix(ENROL_PATH)
            .filter(|t| !t.is_empty())
            .map(|t| self.link_id(t.trim_end_matches('/')));
        match (admin, device, link) {
            (true, _, _) if !self.proof => Verdict::Admin,
            (true, Some(_), _) => Verdict::Admin,
            (true, None, Some(Some(_))) => Verdict::Enrol,
            _ => Verdict::Hole {
                strike: sent.is_some() || matches!(link, Some(None)),
            },
        }
    }

    /// Whether `path` is the admin's (refused on the public origin).
    pub fn is_admin_path(path: &str) -> bool {
        path.strip_prefix("/admin")
            .is_some_and(|r| r.is_empty() || r.starts_with('/'))
    }
}

/// The black hole: what every name the engine does not serve gets, and the
/// admin origin without proof. Fixed status, no body, nothing that varies.
pub fn hole() -> Response {
    let mut r = Response::new(Body::empty());
    *r.status_mut() = StatusCode::MISDIRECTED_REQUEST;
    r.headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// The request's host: the `Host` header, else the URI's authority (HTTP/2).
pub fn request_host(req: &Request) -> Option<&str> {
    req.headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| req.uri().authority().map(|a| a.as_str()))
}

/// The outermost layer: sorts every request before routing. `refuse`
/// answers admin paths on the public origin (the published files alone,
/// so the site's own 404).
pub async fn layer(
    State((door, refuse)): State<(Arc<Door>, axum::Router)>,
    req: Request,
    next: axum::middleware::Next,
) -> Response {
    let v = door.verdict(req.headers(), request_host(&req), req.uri().path());
    match v {
        Verdict::Public if Door::is_admin_path(req.uri().path()) => {
            use tower::ServiceExt;
            match refuse.oneshot(req).await {
                Ok(r) => r,
                Err(e) => match e {},
            }
        }
        Verdict::Public | Verdict::Admin | Verdict::Enrol => next.run(req).await,
        Verdict::Hole { strike } => {
            if strike && let Some(d) = door.defense.get() {
                d.door_strike(&req);
            }
            hole()
        }
    }
}

fn ct_eq(a: &[u8; 16], b: &[u8; 16]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

fn unhex16(s: &str) -> Option<DeviceId> {
    if s.len() != 32 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Parses a device id from its hex form (the admin's device list).
pub fn parse_id(s: &str) -> Option<DeviceId> {
    unhex16(s)
}

/// The hex form of a device id.
pub fn id_hex(id: &DeviceId) -> String {
    hex(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn door() -> Arc<Door> {
        Door::new(
            "https://example.org",
            "https://door.example.org",
            [7; 32],
            true,
            true,
        )
        .unwrap()
    }

    fn with_cookie(v: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("__Host-hammerwright_door={v}")).unwrap(),
        );
        h
    }

    #[test]
    fn hosts_are_sorted_and_proof_is_needed() {
        let d = door();
        let none = HeaderMap::new();
        assert_eq!(
            d.verdict(&none, Some("example.org"), "/admin/"),
            Verdict::Public
        );
        assert_eq!(d.verdict(&none, Some("EXAMPLE.org."), "/"), Verdict::Public);
        let hole = Verdict::Hole { strike: false };
        assert_eq!(d.verdict(&none, Some("door.example.org"), "/admin/"), hole);
        assert_eq!(d.verdict(&none, Some("other.example.org"), "/admin/"), hole);
        assert_eq!(d.verdict(&none, None, "/"), hole);
        let id = [1u8; 16];
        let token = d.device_token(&id);
        // A valid MAC for a record that is not live (revoked) is no proof.
        assert_eq!(
            d.verdict(&with_cookie(&token), Some("door.example.org"), "/admin/"),
            Verdict::Hole { strike: true }
        );
        d.set_devices([id]);
        assert_eq!(
            d.verdict(&with_cookie(&token), Some("door.example.org"), "/admin/"),
            Verdict::Admin
        );
        // The same cookie on another name is the black hole.
        assert_eq!(
            d.verdict(&with_cookie(&token), Some("x.example.org"), "/admin/"),
            Verdict::Hole { strike: true }
        );
        // A forged MAC.
        let forged = format!("{}.{}", hex(&id), hex(&[0u8; 16]));
        assert_eq!(
            d.verdict(&with_cookie(&forged), Some("door.example.org"), "/"),
            Verdict::Hole { strike: true }
        );
        d.set_devices([]);
        assert_eq!(
            d.verdict(&with_cookie(&token), Some("door.example.org"), "/"),
            Verdict::Hole { strike: true }
        );
    }

    #[test]
    fn enrolment_links_carry_their_own_proof() {
        let d = door();
        let id = [9u8; 16];
        let exp = crate::control::now_unix() + 60;
        let t = d.link_token(&id, exp);
        assert_eq!(d.link_id(&t), Some(id));
        let none = HeaderMap::new();
        let path = format!("{ENROL_PATH}{t}");
        assert_eq!(
            d.verdict(&none, Some("door.example.org"), &path),
            Verdict::Enrol
        );
        // A good link on another name is no wrong proof, just the hole.
        assert_eq!(
            d.verdict(&none, Some("nope.example.org"), &path),
            Verdict::Hole { strike: false }
        );
        // Expired, too far ahead, or tampered.
        assert_eq!(d.link_id(&d.link_token(&id, exp - 120)), None);
        assert_eq!(d.link_id(&d.link_token(&id, exp + 2 * LINK_SECONDS)), None);
        assert_eq!(d.link_id(&t.replace('9', "8")), None);
        assert_eq!(
            d.verdict(&none, Some("door.example.org"), &format!("{ENROL_PATH}x")),
            Verdict::Hole { strike: true }
        );
    }

    #[test]
    fn admin_paths() {
        assert!(Door::is_admin_path("/admin"));
        assert!(Door::is_admin_path("/admin/x"));
        assert!(!Door::is_admin_path("/administration"));
    }
}
