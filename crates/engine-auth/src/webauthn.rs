//! WebAuthn (passkey) checks: just enough of CBOR, COSE and the WebAuthn
//! Level 3 ceremonies to register a credential and verify a sign-in.
//!
//! Built on `ring` rather than `webauthn-rs`: webauthn-rs needs OpenSSL,
//! which `deny.toml` bans (rustls/ring is the one crypto stack, and the
//! release binaries are static). Attestation is not checked (the owner's
//! policy: hardware attestation is off by default), so any attestation
//! format is accepted and its statement ignored; what is checked:
//!
//! * client data: the ceremony type, the challenge, the exact origin, and
//!   no cross-origin use;
//! * authenticator data: the SHA-256 of the relying-party ID, user
//!   presence and user verification (passkeys replace passwords, so the
//!   device must check its owner: PIN, fingerprint, face);
//! * sign-in: the signature over `authenticatorData ‖ SHA-256(clientData)`
//!   with the stored key, and the signature counter (a counter that goes
//!   backwards means a cloned authenticator).
//!
//! Algorithms: ES256 (P-256), EdDSA (Ed25519) and RS256, which cover every
//! common authenticator (phones, KeePassXC, Bitwarden, security keys).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// COSE algorithm numbers this module verifies, in order of preference
/// (offered to the browser as `pubKeyCredParams`).
pub const ALGORITHMS: [i64; 3] = [ES256, EDDSA, RS256];
pub const ES256: i64 = -7;
pub const EDDSA: i64 = -8;
pub const RS256: i64 = -257;

const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_BE: u8 = 0x08;
const FLAG_BS: u8 = 0x10;
const FLAG_AT: u8 = 0x40;

/// Why a ceremony was refused. Callers show one generic message; the
/// variant is for logs and tests.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebauthnError {
    #[error("malformed {0}")]
    Malformed(&'static str),
    #[error("wrong ceremony type")]
    Type,
    #[error("wrong origin {0}")]
    Origin(String),
    #[error("wrong relying party")]
    RpId,
    #[error("user presence or verification missing")]
    Verification,
    #[error("unsupported key")]
    Key,
    #[error("bad signature")]
    Signature,
    #[error("signature counter went backwards (cloned authenticator?)")]
    Counter,
}

use WebauthnError::Malformed;

/// The site as a WebAuthn relying party.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelyingParty {
    /// The host name (`example.org`): credentials are bound to it.
    pub id: String,
    /// `https://example.org[:port]`, compared exactly with the browser's.
    pub origin: String,
    /// The separate admin origin (`[auth] admin_url`), also accepted: its
    /// host is `id` or a name under it, so the same passkeys work there.
    pub admin_origin: Option<String>,
}

impl RelyingParty {
    /// From the site's public URL (`https://example.org/path` → id
    /// `example.org`, origin `https://example.org`).
    pub fn from_url(url: &str) -> Option<Self> {
        let (scheme, rest) = url.split_once("://")?;
        if scheme != "https" && scheme != "http" {
            return None;
        }
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.is_empty() || authority.contains('@') {
            return None;
        }
        let host = match authority.strip_prefix('[') {
            Some(v6) => v6.split(']').next()?.to_string(),
            None => authority.split(':').next()?.to_string(),
        };
        Some(Self {
            id: host.to_ascii_lowercase(),
            origin: format!("{scheme}://{}", authority.to_ascii_lowercase()),
            admin_origin: None,
        })
    }

    /// Also accepts `admin_url`'s origin, whose host must be this party's
    /// id or a name under it.
    pub fn with_admin(mut self, admin_url: &str) -> Option<Self> {
        let a = Self::from_url(admin_url)?;
        (a.id == self.id || a.id.ends_with(&format!(".{}", self.id))).then(|| {
            self.admin_origin = Some(a.origin);
            self
        })
    }
}

pub fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn unb64(s: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()
}

// ----- the browser's answer ------------------------------------------------------

/// `PublicKeyCredential` as the page's script posts it (binary fields in
/// base64url).
#[derive(Debug, Clone, Deserialize)]
pub struct Credential {
    pub id: String,
    pub response: CredentialResponse,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialResponse {
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
    /// Registration.
    #[serde(default)]
    pub attestation_object: Option<String>,
    /// Sign-in.
    #[serde(default)]
    pub authenticator_data: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub user_handle: Option<String>,
}

impl Credential {
    pub fn parse(json: &str) -> Result<Self, WebauthnError> {
        if json.len() > 64 * 1024 {
            return Err(Malformed("credential"));
        }
        serde_json::from_str(json).map_err(|_| Malformed("credential"))
    }

    pub fn raw_id(&self) -> Result<Vec<u8>, WebauthnError> {
        unb64(&self.id)
            .filter(|id| !id.is_empty() && id.len() <= 1023)
            .ok_or(Malformed("credential id"))
    }
}

/// Parsed `clientDataJSON` (with its raw bytes, which the signature covers).
#[derive(Debug, Clone)]
pub struct ClientData {
    pub raw: Vec<u8>,
    pub challenge: Vec<u8>,
    kind: String,
    origin: String,
    cross_origin: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientDataJson {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(default)]
    cross_origin: bool,
}

impl ClientData {
    pub fn parse(b64_json: &str) -> Result<Self, WebauthnError> {
        let raw = unb64(b64_json).ok_or(Malformed("client data"))?;
        let j: ClientDataJson =
            serde_json::from_slice(&raw).map_err(|_| Malformed("client data"))?;
        let challenge = unb64(&j.challenge).ok_or(Malformed("challenge"))?;
        Ok(Self {
            raw,
            challenge,
            kind: j.kind,
            origin: j.origin,
            cross_origin: j.cross_origin,
        })
    }

    fn check(&self, rp: &RelyingParty, kind: &str) -> Result<(), WebauthnError> {
        if self.kind != kind {
            return Err(WebauthnError::Type);
        }
        let ours = self.origin == rp.origin || rp.admin_origin.as_ref() == Some(&self.origin);
        if !ours || self.cross_origin {
            return Err(WebauthnError::Origin(self.origin.clone()));
        }
        Ok(())
    }
}

// ----- registration ---------------------------------------------------------------

/// A credential that passed registration, ready to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCredential {
    pub id: Vec<u8>,
    /// The COSE public key as the authenticator sent it.
    pub public_key: Vec<u8>,
    pub alg: i64,
    pub sign_count: u32,
    /// Synced passkey (phone, password manager) rather than one bound to
    /// a single device.
    pub backup_eligible: bool,
    pub aaguid: [u8; 16],
}

/// Check a registration (`navigator.credentials.create`). The caller has
/// already matched `client.challenge` to one it issued (and consumed it).
pub fn verify_registration(
    rp: &RelyingParty,
    client: &ClientData,
    cred: &Credential,
) -> Result<NewCredential, WebauthnError> {
    client.check(rp, "webauthn.create")?;
    let att = cred
        .response
        .attestation_object
        .as_deref()
        .and_then(unb64)
        .ok_or(Malformed("attestation"))?;
    let (obj, _) = cbor::decode(&att, 0).map_err(|_| Malformed("attestation"))?;
    let auth_data = obj
        .get_text("authData")
        .and_then(cbor::Value::as_bytes)
        .ok_or(Malformed("attestation"))?;
    let ad = AuthData::parse(auth_data)?;
    ad.check(rp)?;
    let attested = ad.attested.ok_or(Malformed("attested credential"))?;
    let key = CoseKey::parse(&attested.public_key)?;
    if attested.id != cred.raw_id()? {
        return Err(Malformed("credential id"));
    }
    Ok(NewCredential {
        id: attested.id,
        public_key: attested.public_key,
        alg: key.alg(),
        sign_count: ad.sign_count,
        backup_eligible: ad.flags & FLAG_BE != 0,
        aaguid: attested.aaguid,
    })
}

// ----- sign-in --------------------------------------------------------------------

/// Check a sign-in assertion (`navigator.credentials.get`) against the
/// stored key and counter; returns the new counter. The caller has matched
/// the challenge and looked the credential up by [`Credential::raw_id`].
pub fn verify_assertion(
    rp: &RelyingParty,
    client: &ClientData,
    cred: &Credential,
    public_key: &[u8],
    stored_count: u32,
) -> Result<u32, WebauthnError> {
    client.check(rp, "webauthn.get")?;
    let r = &cred.response;
    let auth_data = r
        .authenticator_data
        .as_deref()
        .and_then(unb64)
        .ok_or(Malformed("authenticator data"))?;
    let sig = r
        .signature
        .as_deref()
        .and_then(unb64)
        .ok_or(Malformed("signature"))?;
    let ad = AuthData::parse(&auth_data)?;
    ad.check(rp)?;
    let mut signed = auth_data.clone();
    signed.extend_from_slice(&Sha256::digest(&client.raw));
    CoseKey::parse(public_key)?.verify(&signed, &sig)?;
    // Authenticators that keep no counter always send 0.
    if (ad.sign_count != 0 || stored_count != 0) && ad.sign_count <= stored_count {
        return Err(WebauthnError::Counter);
    }
    Ok(ad.sign_count)
}

/// A P-256 key nobody holds (the private half is dropped), checked against
/// when a passkey is not on file, so that refusal does the same work.
pub(crate) fn dummy_public_key() -> &'static [u8] {
    static K: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
        use ring::signature::KeyPair;
        let alg = &signature::ECDSA_P256_SHA256_ASN1_SIGNING;
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = signature::EcdsaKeyPair::generate_pkcs8(alg, &rng).expect("a random key");
        let key = signature::EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng)
            .expect("a key just made");
        // Uncompressed: 4, x, y. As COSE: {1: 2, 3: -7, -1: 1, -2: x, -3: y}.
        let p = key.public_key().as_ref();
        let mut out = vec![0xa5, 1, 2, 3, 0x26, 0x20, 1, 0x21, 0x58, 32];
        out.extend_from_slice(&p[1..33]);
        out.extend_from_slice(&[0x22, 0x58, 32]);
        out.extend_from_slice(&p[33..]);
        out
    });
    &K
}

// ----- authenticator data ---------------------------------------------------------

struct Attested {
    aaguid: [u8; 16],
    id: Vec<u8>,
    public_key: Vec<u8>,
}

struct AuthData {
    rp_id_hash: [u8; 32],
    flags: u8,
    sign_count: u32,
    attested: Option<Attested>,
}

impl AuthData {
    fn parse(b: &[u8]) -> Result<Self, WebauthnError> {
        const M: WebauthnError = Malformed("authenticator data");
        if b.len() < 37 {
            return Err(M);
        }
        let rp_id_hash: [u8; 32] = b[..32].try_into().map_err(|_| M)?;
        let flags = b[32];
        let sign_count = u32::from_be_bytes(b[33..37].try_into().map_err(|_| M)?);
        let attested = if flags & FLAG_AT != 0 {
            let rest = &b[37..];
            if rest.len() < 18 {
                return Err(M);
            }
            let aaguid: [u8; 16] = rest[..16].try_into().map_err(|_| M)?;
            let len = usize::from(u16::from_be_bytes([rest[16], rest[17]]));
            let rest = &rest[18..];
            if rest.len() < len || len == 0 || len > 1023 {
                return Err(M);
            }
            let id = rest[..len].to_vec();
            let key_bytes = &rest[len..];
            let (_, used) = cbor::decode(key_bytes, 0).map_err(|_| M)?;
            Some(Attested {
                aaguid,
                id,
                public_key: key_bytes[..used].to_vec(),
            })
        } else {
            None
        };
        Ok(Self {
            rp_id_hash,
            flags,
            sign_count,
            attested,
        })
    }

    fn check(&self, rp: &RelyingParty) -> Result<(), WebauthnError> {
        let want = Sha256::digest(rp.id.as_bytes());
        if !bool::from(subtle::ConstantTimeEq::ct_eq(
            &self.rp_id_hash[..],
            &want[..],
        )) {
            return Err(WebauthnError::RpId);
        }
        if self.flags & FLAG_UP == 0 || self.flags & FLAG_UV == 0 {
            return Err(WebauthnError::Verification);
        }
        // Backed up without being backup-eligible is invalid (§6.3.3).
        if self.flags & FLAG_BS != 0 && self.flags & FLAG_BE == 0 {
            return Err(Malformed("backup flags"));
        }
        Ok(())
    }
}

// ----- COSE keys --------------------------------------------------------------------

enum CoseKey {
    Es256(Vec<u8>),
    Ed25519(Vec<u8>),
    Rs256 { n: Vec<u8>, e: Vec<u8> },
}

impl CoseKey {
    fn parse(bytes: &[u8]) -> Result<Self, WebauthnError> {
        let (m, _) = cbor::decode(bytes, 0).map_err(|_| WebauthnError::Key)?;
        let int = |k: i64| m.get_int(k).and_then(cbor::Value::as_int);
        let bin = |k: i64| m.get_int(k).and_then(cbor::Value::as_bytes);
        match (int(1), int(3)) {
            (Some(2), Some(ES256)) => match (int(-1), bin(-2), bin(-3)) {
                (Some(1), Some(x), Some(y)) if x.len() == 32 && y.len() == 32 => {
                    let mut point = Vec::with_capacity(65);
                    point.push(4);
                    point.extend_from_slice(x);
                    point.extend_from_slice(y);
                    Ok(Self::Es256(point))
                }
                _ => Err(WebauthnError::Key),
            },
            (Some(1), Some(EDDSA)) => match (int(-1), bin(-2)) {
                (Some(6), Some(x)) if x.len() == 32 => Ok(Self::Ed25519(x.to_vec())),
                _ => Err(WebauthnError::Key),
            },
            (Some(3), Some(RS256)) => match (bin(-1), bin(-2)) {
                (Some(n), Some(e)) if n.len() >= 256 && n.len() <= 1024 => Ok(Self::Rs256 {
                    n: n.to_vec(),
                    e: e.to_vec(),
                }),
                _ => Err(WebauthnError::Key),
            },
            _ => Err(WebauthnError::Key),
        }
    }

    fn alg(&self) -> i64 {
        match self {
            Self::Es256(_) => ES256,
            Self::Ed25519(_) => EDDSA,
            Self::Rs256 { .. } => RS256,
        }
    }

    fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<(), WebauthnError> {
        let ok = match self {
            Self::Es256(point) => {
                signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, point)
                    .verify(msg, sig)
            }
            Self::Ed25519(x) => {
                signature::UnparsedPublicKey::new(&signature::ED25519, x).verify(msg, sig)
            }
            Self::Rs256 { n, e } => signature::RsaPublicKeyComponents { n, e }.verify(
                &signature::RSA_PKCS1_2048_8192_SHA256,
                msg,
                sig,
            ),
        };
        ok.map_err(|_| WebauthnError::Signature)
    }
}

// ----- CBOR (RFC 8949), the subset WebAuthn uses ---------------------------------------

pub(crate) mod cbor {
    /// A decoded item; byte and text strings borrow from the input.
    #[derive(Debug, Clone, PartialEq)]
    pub enum Value<'a> {
        Int(i64),
        Bytes(&'a [u8]),
        Text(&'a str),
        Array(Vec<Value<'a>>),
        Map(Vec<(Value<'a>, Value<'a>)>),
        Bool(bool),
        Null,
    }

    impl<'a> Value<'a> {
        pub fn as_int(&self) -> Option<i64> {
            match self {
                Value::Int(i) => Some(*i),
                _ => None,
            }
        }
        pub fn as_bytes(&self) -> Option<&'a [u8]> {
            match self {
                Value::Bytes(b) => Some(b),
                _ => None,
            }
        }
        pub fn get_int(&self, k: i64) -> Option<&Value<'a>> {
            self.get(|key| *key == Value::Int(k))
        }
        pub fn get_text(&self, k: &str) -> Option<&Value<'a>> {
            self.get(|key| *key == Value::Text(k))
        }
        fn get(&self, f: impl Fn(&Value<'a>) -> bool) -> Option<&Value<'a>> {
            match self {
                Value::Map(m) => m.iter().find(|(k, _)| f(k)).map(|(_, v)| v),
                _ => None,
            }
        }
    }

    #[derive(Debug)]
    pub struct Error;

    const MAX_DEPTH: usize = 8;
    const MAX_ITEMS: u64 = 4096;

    /// Decode one item at the start of `b`; returns it and the bytes used.
    /// Definite lengths only (CTAP2 canonical CBOR has no others).
    pub fn decode(b: &[u8], depth: usize) -> Result<(Value<'_>, usize), Error> {
        if depth > MAX_DEPTH {
            return Err(Error);
        }
        let first = *b.first().ok_or(Error)?;
        let (major, info) = (first >> 5, first & 0x1f);
        let (arg, mut at): (u64, usize) = match info {
            0..=23 => (u64::from(info), 1),
            24 => (u64::from(*b.get(1).ok_or(Error)?), 2),
            25 => (u64::from(u16::from_be_bytes(take(b, 1)?)), 3),
            26 => (u64::from(u32::from_be_bytes(take(b, 1)?)), 5),
            27 => (u64::from_be_bytes(take(b, 1)?), 9),
            _ => return Err(Error),
        };
        let v = match major {
            0 => Value::Int(i64::try_from(arg).map_err(|_| Error)?),
            1 => Value::Int(-1 - i64::try_from(arg).map_err(|_| Error)?),
            2 | 3 => {
                let len = usize::try_from(arg).map_err(|_| Error)?;
                let end = at.checked_add(len).ok_or(Error)?;
                let s = b.get(at..end).ok_or(Error)?;
                at = end;
                if major == 2 {
                    Value::Bytes(s)
                } else {
                    Value::Text(std::str::from_utf8(s).map_err(|_| Error)?)
                }
            }
            4 | 5 => {
                if arg > MAX_ITEMS {
                    return Err(Error);
                }
                let mut items = Vec::new();
                let mut pairs = Vec::new();
                for _ in 0..arg {
                    let (k, n) = decode(b.get(at..).ok_or(Error)?, depth + 1)?;
                    at += n;
                    if major == 4 {
                        items.push(k);
                    } else {
                        let (v, n) = decode(b.get(at..).ok_or(Error)?, depth + 1)?;
                        at += n;
                        pairs.push((k, v));
                    }
                }
                if major == 4 {
                    Value::Array(items)
                } else {
                    Value::Map(pairs)
                }
            }
            7 => match info {
                20 => Value::Bool(false),
                21 => Value::Bool(true),
                22 => Value::Null,
                _ => return Err(Error),
            },
            _ => return Err(Error),
        };
        Ok((v, at))
    }

    fn take<const N: usize>(b: &[u8], from: usize) -> Result<[u8; N], Error> {
        b.get(from..from + N)
            .and_then(|s| s.try_into().ok())
            .ok_or(Error)
    }

    /// Encoding, for the software authenticator.
    #[cfg(any(test, feature = "softkey"))]
    pub fn encode(v: &Value<'_>, out: &mut Vec<u8>) {
        fn head(major: u8, n: u64, out: &mut Vec<u8>) {
            let m = major << 5;
            if n < 24 {
                out.push(m | n as u8);
            } else if n <= 0xff {
                out.extend([m | 24, n as u8]);
            } else if n <= 0xffff {
                out.push(m | 25);
                out.extend((n as u16).to_be_bytes());
            } else if n <= 0xffff_ffff {
                out.push(m | 26);
                out.extend((n as u32).to_be_bytes());
            } else {
                out.push(m | 27);
                out.extend(n.to_be_bytes());
            }
        }
        match v {
            Value::Int(i) if *i >= 0 => head(0, *i as u64, out),
            Value::Int(i) => head(1, (-1 - *i) as u64, out),
            Value::Bytes(b) => {
                head(2, b.len() as u64, out);
                out.extend_from_slice(b);
            }
            Value::Text(t) => {
                head(3, t.len() as u64, out);
                out.extend_from_slice(t.as_bytes());
            }
            Value::Array(a) => {
                head(4, a.len() as u64, out);
                a.iter().for_each(|x| encode(x, out));
            }
            Value::Map(m) => {
                head(5, m.len() as u64, out);
                for (k, x) in m {
                    encode(k, out);
                    encode(x, out);
                }
            }
            Value::Bool(b) => out.push(if *b { 0xf5 } else { 0xf4 }),
            Value::Null => out.push(0xf6),
        }
    }
}

// ----- a software authenticator for tests ------------------------------------------------

/// A software passkey (ES256), standing in for a phone or password manager
/// in tests: it answers the options the server sends with what a browser
/// would post back.
#[cfg(any(test, feature = "softkey"))]
pub mod softkey {
    use super::*;
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

    pub struct SoftKey {
        pub id: Vec<u8>,
        pub user_handle: Vec<u8>,
        key: EcdsaKeyPair,
        pkcs8: Vec<u8>,
        pub counter: u32,
        /// Flags to report (user present + verified by default).
        pub flags: u8,
    }

    impl SoftKey {
        pub fn new() -> Self {
            let rng = SystemRandom::new();
            let pkcs8 =
                EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).expect("key");
            let key =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
                    .expect("key");
            Self {
                id: crate::secret::token().into_bytes(),
                user_handle: Vec::new(),
                key,
                pkcs8: pkcs8.as_ref().to_vec(),
                counter: 0,
                flags: FLAG_UP | FLAG_UV,
            }
        }

        /// The key as JSON, private key included, for a test tool that
        /// signs across runs (`engine control softkey` in fault-injection
        /// builds); [`Self::load`] reads it back.
        pub fn save(&self) -> serde_json::Value {
            serde_json::json!({
                "id": b64(&self.id),
                "user_handle": b64(&self.user_handle),
                "pkcs8": b64(&self.pkcs8),
                "counter": self.counter,
                "flags": self.flags,
            })
        }

        pub fn load(v: &serde_json::Value) -> Option<Self> {
            let field = |k: &str| v.get(k)?.as_str().and_then(unb64);
            let pkcs8 = field("pkcs8")?;
            let key = EcdsaKeyPair::from_pkcs8(
                &ECDSA_P256_SHA256_ASN1_SIGNING,
                &pkcs8,
                &SystemRandom::new(),
            )
            .ok()?;
            Some(Self {
                id: field("id")?,
                user_handle: field("user_handle")?,
                key,
                pkcs8,
                counter: u32::try_from(v.get("counter")?.as_u64()?).ok()?,
                flags: u8::try_from(v.get("flags")?.as_u64()?).ok()?,
            })
        }

        fn cose(&self) -> Vec<u8> {
            let p = self.key.public_key().as_ref();
            let mut out = Vec::new();
            cbor::encode(
                &cbor::Value::Map(vec![
                    (cbor::Value::Int(1), cbor::Value::Int(2)),
                    (cbor::Value::Int(3), cbor::Value::Int(ES256)),
                    (cbor::Value::Int(-1), cbor::Value::Int(1)),
                    (cbor::Value::Int(-2), cbor::Value::Bytes(&p[1..33])),
                    (cbor::Value::Int(-3), cbor::Value::Bytes(&p[33..65])),
                ]),
                &mut out,
            );
            out
        }

        fn client_data(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
            serde_json::json!({ "type": kind, "challenge": challenge, "origin": origin })
                .to_string()
                .into_bytes()
        }

        fn auth_data(&self, rp_id: &str, attested: bool) -> Vec<u8> {
            let mut ad = Sha256::digest(rp_id.as_bytes()).to_vec();
            ad.push(self.flags | if attested { FLAG_AT } else { 0 });
            ad.extend(self.counter.to_be_bytes());
            if attested {
                ad.extend([0u8; 16]);
                ad.extend((self.id.len() as u16).to_be_bytes());
                ad.extend(&self.id);
                ad.extend(self.cose());
            }
            ad
        }

        /// Answer creation options (the JSON the server sent): returns the
        /// credential JSON the page would post.
        pub fn create(&mut self, options: &serde_json::Value, origin: &str) -> String {
            let pk = &options["publicKey"];
            let rp_id = pk["rp"]["id"].as_str().expect("rp.id");
            self.user_handle = unb64(pk["user"]["id"].as_str().expect("user.id")).unwrap();
            let cd = Self::client_data(
                "webauthn.create",
                pk["challenge"].as_str().expect("challenge"),
                origin,
            );
            let ad = self.auth_data(rp_id, true);
            let mut att = Vec::new();
            cbor::encode(
                &cbor::Value::Map(vec![
                    (cbor::Value::Text("fmt"), cbor::Value::Text("none")),
                    (cbor::Value::Text("attStmt"), cbor::Value::Map(vec![])),
                    (cbor::Value::Text("authData"), cbor::Value::Bytes(&ad)),
                ]),
                &mut att,
            );
            serde_json::json!({
                "id": b64(&self.id),
                "type": "public-key",
                "response": { "clientDataJSON": b64(&cd), "attestationObject": b64(&att) },
            })
            .to_string()
        }

        /// Answer sign-in options with an assertion.
        pub fn get(&mut self, options: &serde_json::Value, origin: &str) -> String {
            let pk = &options["publicKey"];
            let rp_id = pk["rpId"].as_str().expect("rpId");
            self.counter += 1;
            let cd = Self::client_data(
                "webauthn.get",
                pk["challenge"].as_str().expect("challenge"),
                origin,
            );
            let ad = self.auth_data(rp_id, false);
            let mut signed = ad.clone();
            signed.extend_from_slice(&Sha256::digest(&cd));
            let sig = self.key.sign(&SystemRandom::new(), &signed).expect("sign");
            serde_json::json!({
                "id": b64(&self.id),
                "type": "public-key",
                "response": {
                    "clientDataJSON": b64(&cd),
                    "authenticatorData": b64(&ad),
                    "signature": b64(sig.as_ref()),
                    "userHandle": b64(&self.user_handle),
                },
            })
            .to_string()
        }
    }

    impl Default for SoftKey {
        fn default() -> Self {
            Self::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::softkey::SoftKey;
    use super::*;

    fn rp() -> RelyingParty {
        RelyingParty::from_url("https://example.org/sub").unwrap()
    }

    fn create_options(challenge: &[u8]) -> serde_json::Value {
        serde_json::json!({ "publicKey": {
            "rp": { "id": "example.org" }, "user": { "id": b64(b"handle") },
            "challenge": b64(challenge) } })
    }

    fn get_options(challenge: &[u8]) -> serde_json::Value {
        serde_json::json!({ "publicKey": { "rpId": "example.org", "challenge": b64(challenge) } })
    }

    fn register(key: &mut SoftKey) -> NewCredential {
        let json = key.create(&create_options(b"c1"), "https://example.org");
        let cred = Credential::parse(&json).unwrap();
        let client = ClientData::parse(&cred.response.client_data_json).unwrap();
        assert_eq!(client.challenge, b"c1");
        verify_registration(&rp(), &client, &cred).unwrap()
    }

    fn sign_in(
        key: &mut SoftKey,
        stored: &NewCredential,
        origin: &str,
    ) -> Result<u32, WebauthnError> {
        let json = key.get(&get_options(b"c2"), origin);
        let cred = Credential::parse(&json).unwrap();
        let client = ClientData::parse(&cred.response.client_data_json).unwrap();
        assert_eq!(cred.raw_id().unwrap(), stored.id);
        verify_assertion(&rp(), &client, &cred, &stored.public_key, stored.sign_count)
    }

    #[test]
    fn the_dummy_key_is_a_real_key() {
        let k = CoseKey::parse(dummy_public_key()).unwrap();
        assert!(matches!(&k, CoseKey::Es256(p) if p.len() == 65));
        assert!(k.verify(b"x", &[0; 70]).is_err());
    }

    #[test]
    fn admin_origin_must_be_under_the_passkey_domain() {
        let rp = RelyingParty::from_url("https://example.org").unwrap();
        let a = rp.clone().with_admin("https://desk.example.org").unwrap();
        assert_eq!(a.admin_origin.as_deref(), Some("https://desk.example.org"));
        assert!(
            rp.clone()
                .with_admin("https://example.org.evil.net")
                .is_none()
        );
        assert!(rp.with_admin("https://badexample.org").is_none());
    }

    #[test]
    fn relying_party_from_url() {
        let r = RelyingParty::from_url("http://LOCALHOST:4400/x?y").unwrap();
        assert_eq!(r.id, "localhost");
        assert_eq!(r.origin, "http://localhost:4400");
        assert!(RelyingParty::from_url("ftp://x").is_none());
        assert!(RelyingParty::from_url("https://u@x").is_none());
    }

    #[test]
    fn register_and_sign_in() {
        let mut key = SoftKey::new();
        let stored = register(&mut key);
        assert_eq!(stored.alg, ES256);
        assert_eq!(sign_in(&mut key, &stored, "https://example.org"), Ok(1));
    }

    #[test]
    fn a_saved_key_signs_where_it_left_off() {
        let mut key = SoftKey::new();
        let stored = register(&mut key);
        assert_eq!(sign_in(&mut key, &stored, "https://example.org"), Ok(1));
        let mut again = SoftKey::load(&key.save()).expect("loads");
        assert_eq!(again.id, key.id);
        assert_eq!(sign_in(&mut again, &stored, "https://example.org"), Ok(2));
        assert!(SoftKey::load(&serde_json::json!({ "id": "x" })).is_none());
    }

    #[test]
    fn refusals() {
        let mut key = SoftKey::new();
        let stored = register(&mut key);
        // Another origin (a phishing site relaying the challenge).
        assert!(matches!(
            sign_in(&mut key, &stored, "https://example.org.evil"),
            Err(WebauthnError::Origin(_))
        ));
        // A cloned authenticator replays an older counter.
        let mut later = stored.clone();
        later.sign_count = 50;
        assert_eq!(
            sign_in(&mut key, &later, "https://example.org"),
            Err(WebauthnError::Counter)
        );
        // No user verification (a key without PIN or biometrics).
        key.flags = FLAG_UP;
        assert_eq!(
            sign_in(&mut key, &stored, "https://example.org"),
            Err(WebauthnError::Verification)
        );
        // A signature by another key.
        let mut other = SoftKey::new();
        other.id = key.id.clone();
        let other_stored = register(&mut other);
        assert_ne!(other_stored.public_key, stored.public_key);
        key.flags = FLAG_UP | FLAG_UV;
        let json = other.get(&get_options(b"c3"), "https://example.org");
        let cred = Credential::parse(&json).unwrap();
        let client = ClientData::parse(&cred.response.client_data_json).unwrap();
        assert_eq!(
            verify_assertion(&rp(), &client, &cred, &stored.public_key, 0),
            Err(WebauthnError::Signature)
        );
        // A registration answer used for sign-in.
        let json = key.create(&create_options(b"c4"), "https://example.org");
        let cred = Credential::parse(&json).unwrap();
        let client = ClientData::parse(&cred.response.client_data_json).unwrap();
        assert_eq!(
            verify_assertion(&rp(), &client, &cred, &stored.public_key, 0),
            Err(WebauthnError::Type)
        );
    }

    #[test]
    fn cbor_rejects_garbage() {
        for bad in [
            &[0x1f][..],
            &[0x5a, 0xff, 0xff, 0xff, 0xff],
            &[0xa1],
            &[0x9f],
        ] {
            assert!(cbor::decode(bad, 0).is_err(), "{bad:?}");
        }
        let mut deep = vec![0x81; 20];
        deep.push(0x00);
        assert!(cbor::decode(&deep, 0).is_err());
    }
}
